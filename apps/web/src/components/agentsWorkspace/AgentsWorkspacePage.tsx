/* oxlint-disable t3code/no-manual-memo, t3code/no-unreasoned-state-sync, shadcn/no-restyle -- The orchestration workspace derives conversations from live orchestration state. */
import { Outlet, useNavigate } from "@tanstack/react-router";
import { msg, T, useGT, useLocale, useMessages } from "gt-react";
import {
  ArrowLeftIcon,
  BotIcon,
  CircleAlertIcon,
  CopyIcon,
  LockIcon,
  Settings2Icon,
  ListChecksIcon,
  MaximizeIcon,
  MoreHorizontalIcon,
  PencilIcon,
  PauseIcon,
  Pin as PinIcon,
  PlayIcon,
  RotateCcwIcon,
  Trash2Icon,
  Undo2Icon,
  UsersIcon,
  ZoomInIcon,
  ZoomOutIcon,
  WorkflowIcon,
} from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";

import { requestConfirmDialog } from "~/confirmDialog";
import { type AddedProjectPath } from "~/hooks/useAddProjectAtPath";
import { useEnvironmentSettings } from "~/hooks/useSettings";
import { lastUsedProjectKeySchema } from "~/hooks/useHandleNewThread";
import { useLocalStorage } from "~/hooks/useLocalStorage";
import { useOpenProjectFolder } from "~/hooks/useOpenProjectFolder";
import { cn } from "~/lib/utils";
import { useProjects, useQuietThreadShell } from "~/state/entities";
import { useEnvironmentProviders } from "~/state/environments";
import { openAddProjectDialogWith } from "../AddProjectDialog";
import { Button } from "../ui/button";
import { toastManager } from "../ui/toast";
import { Menu, MenuItem, MenuItemLabel, MenuPopup, MenuSeparator, MenuTrigger } from "../ui/menu";
import { SidebarInset } from "../ui/sidebar";
import {
  AgentsConversationList,
  type ConversationRow,
  type DeletedConversationRow,
} from "./AgentsConversationList";
import { DeleteTeamDialog } from "./DeleteTeamDialog";
import {
  AgentsWorkspaceProvider,
  useAgentsWorkspaceContext,
  type WorkspaceConversation,
} from "./AgentsWorkspaceContext";
import { AgentCanvas, type AgentCanvasHandle } from "./AgentCanvas";
import { AgentDetailsWindow } from "./AgentDetailsWindow";
import { AgentLanding } from "./AgentLanding";
import {
  AGENTS_WORKSPACE_PROJECT_STORAGE_KEY,
  agentsWorkspaceProjectChoices,
  agentsWorkspaceProjectKey,
  resolveAgentsWorkspaceProject,
} from "./agentsProjectSelection";
import { modelLabelForSlug, providerOptionFor } from "./agentModelLabels";
import { backupModelBadge } from "./stoppedRecovery";
import { canChangeAgentModel } from "./agentModelLock";
import { shownAgentStatus } from "./heldRuns";
import { TeamSessionPane } from "./TeamSessionPane";
import { useSessionOpening } from "./useSessionOpening";
import {
  restoreWorkflow,
  workflowChanged,
  workflowSnapshot,
  type WorkflowSnapshot,
} from "./workflowDraft";
import { groupBatchDeadline, replyDelaySeconds } from "./replyBatching";
import {
  failedRequestForAgent,
  interruptedMembers,
  stoppedTaskIds,
  workingMembers,
} from "./groupChat";
import { TeamChat } from "./TeamChat";
import { AgentAccessMenu, AgentModelControls } from "./AgentRunControls";
import { TeamOverview, type OverviewTab } from "./TeamOverview";
import type { InspectorTab } from "./useAgentsWorkspace";
import { EditTeamDialog } from "./EditTeamDialog";
import { AddTeamMembersDialog, WorkflowDesignerDialog } from "./TeamDialogs";
import { LegacyWorkflowDesigner } from "./LegacyWorkflowDesigner";
import { TeamProposalsPanel } from "./TeamProposalsPanel";
import { TeamTasksPanel } from "./TeamTasksPanel";
import { MermaidWorkflowPanel } from "./MermaidWorkflowPanel";
import { TeamWorkflowChecks } from "./WorkflowIssues";
import { applyMermaidWorkflow, workflowToMermaid } from "./workflowMermaid";
import { teamWorkflowLockReasonForGroup } from "./workflowLock";
import { scopeWorkflowToConversation } from "./workflowScope";
import { isGroupDeleted, isGroupDeletionExpired, visibleWorkspaceState } from "./teamDeletion";
import { groupActivityEvents } from "./teamActivity";
import { conversationHeaderTabs } from "./conversationTabs";
import { restoreRemovedAgentWithFreeName } from "./workspaceState";
import { queuedTasks } from "./taskQueue";
import {
  orderRowsByProject,
  otherProjectRows,
  rememberProjectState,
  useOtherProjectWorkspaces,
  withProjectName,
} from "./otherProjectRows";
import { buildMembersForTeam } from "./teamDraft";
import { AgentAvatar, SegmentedTabs, StatusPill } from "./WorkspaceChrome";
import { type AgentStatus, type AgentsWorkspaceState, type WorkspaceAgent } from "./types";
import type { WorkspaceTask } from "./types";
import { teamAccessState } from "./executionMode";
import { boardCards } from "./taskCards";
import { withoutLeadingMention } from "./teamChatMentions";
import { AgentSessionPane, type AgentSessionView } from "./AgentSessionPane";
import { useSyncAgentProfile } from "./useSyncAgentProfile";
import { ThreadChipOpenContext } from "../threadChipOpen";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import { environmentThreadShells } from "~/state/threads";
import { scopeThreadRef } from "@ortres/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@ortres/contracts";
import { routeMention, teamSessions, teamStatus, teamTaskCount } from "./workspaceChat";

type MiddleTab = "chat" | "workflow" | "tasks";
type MobilePane = "list" | "chat";

const AGENT_UNDO_TTL_MS = 60 * 60 * 1000;

const TASK_COLUMNS = [
  ["queued", msg("Queued")],
  ["running", msg("In progress")],
  ["completed", msg("Completed")],
  ["failed", msg("Failed")],
] as const;

/** Stop for a watched member's session, while that member is working. */
function sessionRun(
  working: ReturnType<typeof workingMembers>,
  agentId: string,
  stop: (requestId: string) => void,
): { readonly stopping: boolean; readonly onStop: () => void } | undefined {
  const runs = working.filter((member) => member.agent.id === agentId);
  return runs.length === 0
    ? undefined
    : {
        stopping: runs.every((run) => run.stopping),
        onStop: () => {
          for (const run of runs) stop(run.requestId);
        },
      };
}

const teamSubtitle = (gt: ReturnType<typeof useGT>, memberCount: number, taskCount: number) =>
  taskCount === 0
    ? gt("{memberCount, plural, one {{memberCount} member} other {{memberCount} members}}", {
        memberCount,
      })
    : gt(
        "{memberCount, plural, one {{memberCount} member} other {{memberCount} members}} · {taskCount, plural, one {{taskCount} task} other {{taskCount} tasks}}",
        { memberCount, taskCount },
      );

export function AgentsWorkspacePage({
  requestedConversation = null,
}: {
  readonly requestedConversation?: WorkspaceConversation | null;
}) {
  const projects = useProjects();
  const [rememberedProjectKey, setRememberedProjectKey] = useLocalStorage(
    AGENTS_WORKSPACE_PROJECT_STORAGE_KEY,
    null,
    lastUsedProjectKeySchema,
  );
  const project = resolveAgentsWorkspaceProject(projects, rememberedProjectKey);
  const projectChoices = agentsWorkspaceProjectChoices(projects);
  const navigate = useNavigate();
  const selectProject = (key: string, open?: ProjectConversation) => {
    if (key === rememberedProjectKey) return;
    setRememberedProjectKey(key);
    // The team or agent picked from the list (or a team that moved along) opens in its project;
    // otherwise the previous project's conversation is not in this one, so show the landing page.
    void navigate({
      to: "/agents",
      search:
        open === undefined ? {} : open.kind === "group" ? { team: open.id } : { agent: open.id },
      replace: true,
    });
  };

  if (project === null) {
    return (
      <SidebarInset className="h-dvh min-h-0 overflow-hidden">
        <div className="grid h-full place-items-center bg-background p-8 text-foreground">
          <div className="max-w-sm text-center">
            <BotIcon className="mx-auto size-8 text-muted-foreground" />
            <h1 className="mt-3 text-lg font-semibold">
              <T>Agent workspace</T>
            </h1>
            <p className="mt-1 text-sm text-muted-foreground">
              <T>Add a project to start designing your AI team.</T>
            </p>
          </div>
        </div>
      </SidebarInset>
    );
  }

  return (
    <AgentsWorkspacePageContent
      project={project}
      projectChoices={projectChoices}
      onSelectProject={selectProject}
      requestedConversation={requestedConversation}
    />
  );
}

/** A team or agent to open once the page has switched to its project. */
type ProjectConversation = { readonly kind: "group" | "agent"; readonly id: string };

type AgentsProjectChoice = {
  readonly key: string;
  readonly title: string;
  readonly subtitle: string;
  readonly project: { readonly id: string; readonly environmentId: string };
};

/** Settings and providers are scoped to a project, so this mounts only once one exists. */
function AgentsWorkspacePageContent({
  project,
  projectChoices,
  onSelectProject,
  requestedConversation,
}: {
  readonly project: NonNullable<ReturnType<typeof useProjects>[number]>;
  readonly projectChoices: ReadonlyArray<AgentsProjectChoice>;
  readonly onSelectProject: (key: string, open?: ProjectConversation) => void;
  readonly requestedConversation: WorkspaceConversation | null;
}) {
  const providers = useEnvironmentProviders().get(project.environmentId) ?? [];
  const settings = useEnvironmentSettings(project.environmentId);
  return (
    <AgentsWorkspaceProvider
      // The provider owns project-scoped state, so a project change must remount it.
      key={agentsWorkspaceProjectKey(project)}
      project={project}
      providers={providers}
      settings={settings}
      requestedConversation={requestedConversation}
    >
      <AgentsWorkspaceLayout
        projectChoices={projectChoices}
        selectedProjectKey={agentsWorkspaceProjectKey(project)}
        onSelectProject={onSelectProject}
      />
      <Outlet />
    </AgentsWorkspaceProvider>
  );
}

function AgentsWorkspaceLayout({
  projectChoices,
  selectedProjectKey,
  onSelectProject,
}: {
  readonly projectChoices: ReadonlyArray<AgentsProjectChoice>;
  readonly selectedProjectKey: string;
  readonly onSelectProject: (key: string, open?: ProjectConversation) => void;
}) {
  const gt = useGT();
  const navigate = useNavigate();
  const openProjectFolder = useOpenProjectFolder();
  const [designerOpen, setDesignerOpen] = useState(false);
  /** The team's workflow as it was when the designer opened, for Save / Cancel. */
  const [designerSnapshot, setDesignerSnapshot] = useState<WorkflowSnapshot | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<{ id: string; name: string } | null>(null);
  /** The team whose name the user asked to edit from an undo toast. */
  const [renameTeamId, setRenameTeamId] = useState<string | null>(null);
  /**
   * Standalone agents deleted this visit, with the workspace each was in, for the undo window.
   * They wait under "Recently deleted" with the deleted teams, not in a toast of their own.
   */
  const [deletedAgents, setDeletedAgents] = useState<
    ReadonlyArray<{ agent: WorkspaceAgent; before: AgentsWorkspaceState; deletedAt: string }>
  >([]);
  /** Applies Mermaid code to the open team: new nodes join as members, links are replaced. */
  const applyTeamMermaid = (code: string) => {
    if (activeGroup === null || isGroupDeleted(activeGroup) || !workspace.canOperate) return;
    const groupId = activeGroup.id;
    const harness = providerOptions[0];
    workspace.setState((current) => {
      if (teamWorkflowLockReasonForGroup(current, groupId) !== null) return current;
      return applyMermaidWorkflow(current, {
        groupId,
        parentId: activeGroup.deputyId ?? activeGroup.leaderId ?? leader?.id ?? null,
        code,
        harness:
          harness === undefined
            ? null
            : { id: harness.id, label: harness.label, model: harness.models[0]?.slug ?? "" },
      });
    });
  };

  /** Asks the deputy to design the workflow; its ```mermaid reply can be applied from the chat. */
  const askDeputyToDesign = () => {
    if (activeGroup === null || isGroupDeleted(activeGroup) || !workspace.canOperate) return;
    if (teamWorkflowLockReasonForGroup(workspace.state, activeGroup.id) !== null) return;
    const deputyId = activeGroup.deputyId ?? leader?.id ?? null;
    if (deputyId === null) return;
    const deputy = members.find((member) => member.id === deputyId);
    // Same path as a team message, so the deputy's real session receives it and answers in chat.
    workspace.queueGroupMessage({
      groupId: activeGroup.id,
      agentId: deputyId,
      text: gt(
        '@{deputy} Please design this team\'s workflow and write each member\'s system prompt. Members: {members}. Reply with one Mermaid flowchart in a ```mermaid block: use member names as node labels; draw each link as an arrow with what it means on its label: -->|delegates|, -->|reports to|, -->|then| (waits for), <-->|talks|; add "on success", "on failure" or "on approval" for conditions and "max N" on any loop. For each member add lines like "%% prompt Node: what it owns, how it works, what it hands back". You may add members the work needs.',
        {
          deputy: deputy?.name ?? gt("Manager"),
          members: members.map((member) => member.name).join(", "),
        },
      ),
    });
    setDesignerOpen(false);
    setMiddleTab("chat");
  };

  const [mobilePane, setMobilePane] = useState<MobilePane>("list");
  const sessionOpening = useSessionOpening();
  const openAgentChat = (id: string) => {
    sessionOpening.clear();
    setViewedSessionAgentId(null);
    setAgentSessionView(null);
    selectConversation({ kind: "agent", id });
    setMiddleTab("chat");
    // The sessions box lives in the list pane; opening one has to show the chat on phones.
    setMobilePane("chat");
  };
  /**
   * A member's session opens in the main pane, read-only, like a chat with an agent without its
   * composer: the team page is for watching, the team chat for talking.
   */
  const [viewedSessionAgentId, setViewedSessionAgentId] = useState<string | null>(null);
  /** A lone agent's session in the main pane, or the blank chat that starts one. */
  const [agentSessionView, setAgentSessionView] = useState<AgentSessionView | null>(null);
  const [addMembersOpen, setAddMembersOpen] = useState(false);
  const {
    project,
    workspace,
    providerOptions,
    marketplace,
    conversation,
    activeGroup,
    members,
    leader,
    selectConversation,
  } = useAgentsWorkspaceContext();
  const state = workspace.state;
  const workflowConnectMode = workspace.connectMode;
  const setWorkflowConnectMode = workspace.setConnectMode;
  const providers = useEnvironmentProviders().get(project.environmentId) ?? [];
  const showSkillsInSlashMenu = useEnvironmentSettings(
    project.environmentId,
    (settings) => settings.showSkillsInSlashMenu,
  );
  const isDeleted = activeGroup !== null && isGroupDeleted(activeGroup);
  // Saving needs orchestration:operate; without it every edit would be dropped, so nothing edits.
  const readOnly = isDeleted || !workspace.canOperate;
  const deletedExpired = isDeleted && activeGroup !== null && isGroupDeletionExpired(activeGroup);
  // Phones hide the list while a chat is open. With nothing left to show (deleted agent, deleted
  // team), the list takes over instead of a landing view that has no way back on a phone.
  const shownMobilePane = conversation === null ? "list" : mobilePane;
  const visibleState = visibleWorkspaceState(state);
  const renameTeam =
    renameTeamId === null
      ? null
      : (state.groups.find(
          (candidate) => candidate.id === renameTeamId && candidate.deletedAt === undefined,
        ) ?? null);
  // New members created from Mermaid code use the first available harness.
  const firstHarness = providerOptions[0];
  const mermaidHarness =
    firstHarness === undefined
      ? null
      : {
          id: firstHarness.id,
          label: firstHarness.label,
          model: firstHarness.models[0]?.slug ?? "",
        };
  const [middleTab, setMiddleTab] = useState<MiddleTab>("chat");
  const [overviewOpen, setOverviewOpen] = useState(false);
  const [overviewTab, setOverviewTab] = useState<OverviewTab>("members");
  const [failedMembersOnly, setFailedMembersOnly] = useState(false);

  const agent =
    conversation?.kind === "agent"
      ? (state.agents.find((candidate) => candidate.id === conversation.id) ?? null)
      : null;
  const isGroup = activeGroup !== null;
  // A team that is still working may be viewed, but its workflow graph stays as it is.
  const locale = useLocale();
  const workflowLockReason =
    activeGroup === null ? null : teamWorkflowLockReasonForGroup(state, activeGroup.id, locale);

  // Leave Connect mode as soon as the workflow locks, so the canvas does not stay armed.
  useEffect(() => {
    if (workflowLockReason !== null && workflowConnectMode) {
      setWorkflowConnectMode(false);
    }
  }, [workflowLockReason, workflowConnectMode, setWorkflowConnectMode]);

  // A soft-deleted or purged team cannot stay selected: fall back to the empty workspace.
  useEffect(() => {
    if (conversation?.kind !== "group") return;
    const group = state.groups.find((candidate) => candidate.id === conversation.id);
    if (group === undefined || group.deletedAt !== undefined) selectConversation(null);
  }, [conversation, state.groups, selectConversation]);

  const rows = useMemo<ReadonlyArray<ConversationRow>>(() => {
    const lastMessage = (id: string) => {
      const log = state.messages[id] ?? [];
      const message = log[log.length - 1];
      return message === undefined
        ? {}
        : { lastMessageAt: message.at, lastMessageRole: message.role };
    };
    const groupRows = visibleState.groups.map((group) => {
      const groupMembers = visibleState.agents.filter(
        (candidate) => candidate.groupId === group.id,
      );
      const taskCount = teamTaskCount(groupMembers, visibleState.tasks);
      const sessions = teamSessions(
        groupMembers,
        visibleState.tasks,
        (member) => modelLabelForSlug(providerOptions, member.providerInstanceId, member.model),
        group,
        (member) => providerOptionFor(providerOptions, member.providerInstanceId),
        state.groupRequests,
      );
      return {
        ...lastMessage(group.id),
        key: `group:${group.id}`,
        kind: "group" as const,
        id: group.id,
        name: group.name,
        avatar: group.avatar,
        subtitle: teamSubtitle(gt, groupMembers.length, taskCount),
        color: group.color,
        status: teamStatus(groupMembers, state.groupRequests, visibleState.tasks),
        favorite: group.favorite ?? false,
        groupId: null,
        editable: group.ownerIsUser === true,
        sessions,
      };
    });
    const agentRows = visibleState.agents
      .filter((candidate) => candidate.groupId === null)
      .map((candidate) => ({
        ...lastMessage(candidate.id),
        key: `agent:${candidate.id}`,
        kind: "agent" as const,
        id: candidate.id,
        name: candidate.name,
        avatar: candidate.avatar,
        subtitle: [candidate.role, candidate.providerLabel].filter(Boolean).join(" • "),
        color: candidate.color,
        status: candidate.status,
        favorite: candidate.favorite ?? false,
        groupId: candidate.groupId,
        profileId: candidate.profileId,
        sessions: teamSessions(
          [candidate],
          visibleState.tasks,
          (member) => modelLabelForSlug(providerOptions, member.providerInstanceId, member.model),
          undefined,
          (member) => providerOptionFor(providerOptions, member.providerInstanceId),
          state.groupRequests,
        ),
      }));
    const ownRows = [...groupRows, ...agentRows];
    if (projectChoices.length <= 1) return ownRows;
    return ownRows.map((row) => ({
      ...row,
      subtitle: withProjectName(row.subtitle, project.title),
    }));
  }, [
    project.title,
    projectChoices.length,
    gt,
    providerOptions,
    state.groupRequests,
    state.messages,
    visibleState.agents,
    visibleState.groups,
    visibleState.tasks,
  ]);

  // Every folder's teams and agents share one list; the other folders' rows are read-only
  // summaries that switch the page to their project when opened.
  const otherWorkspaces = useOtherProjectWorkspaces(projectChoices, selectedProjectKey);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- keeps this folder's rows on screen while the page remounts for another folder
  useEffect(() => {
    rememberProjectState(selectedProjectKey, state);
  }, [selectedProjectKey, state]);
  const listRows = useMemo<ReadonlyArray<ConversationRow>>(
    () =>
      orderRowsByProject(projectChoices, selectedProjectKey, rows, otherWorkspaces, (entry) =>
        otherProjectRows(
          entry,
          (memberCount, taskCount) => teamSubtitle(gt, memberCount, taskCount),
          (members, other, group) => {
            const visible = visibleWorkspaceState(other);
            return teamSessions(
              members,
              visible.tasks,
              (member) =>
                modelLabelForSlug(providerOptions, member.providerInstanceId, member.model),
              group,
              (member) => providerOptionFor(providerOptions, member.providerInstanceId),
              other.groupRequests,
            );
          },
        ),
      ),
    [gt, otherWorkspaces, projectChoices, providerOptions, rows, selectedProjectKey],
  );

  const deletedRows = useMemo<ReadonlyArray<DeletedConversationRow>>(() => {
    const agentRows = deletedAgents.map(({ agent: removed, deletedAt }) => ({
      key: `agent:${removed.id}`,
      kind: "agent" as const,
      id: removed.id,
      name: removed.name,
      avatar: removed.avatar,
      subtitle: [removed.role, removed.providerLabel].filter(Boolean).join(" • "),
      color: removed.color,
      status: removed.status,
      favorite: removed.favorite ?? false,
      groupId: null,
      deletedAt,
    }));
    const groupRows = state.groups
      .filter((group) => isGroupDeleted(group))
      .toSorted((left, right) => Date.parse(right.deletedAt!) - Date.parse(left.deletedAt!))
      .map((group) => {
        const groupMembers = state.agents.filter((candidate) => candidate.groupId === group.id);
        const taskCount = teamTaskCount(groupMembers, state.tasks);
        const message = (state.messages[group.id] ?? []).at(-1);
        return {
          key: `group:${group.id}`,
          kind: "group" as const,
          id: group.id,
          name: group.name,
          avatar: group.avatar,
          subtitle: teamSubtitle(gt, groupMembers.length, taskCount),
          color: group.color,
          status: teamStatus(groupMembers, state.groupRequests, state.tasks),
          favorite: group.favorite ?? false,
          groupId: null,
          deletedAt: group.deletedAt!,
          ...(message === undefined
            ? {}
            : { lastMessageAt: message.at, lastMessageRole: message.role }),
        };
      });
    return [...agentRows, ...groupRows].toSorted(
      (left, right) => Date.parse(right.deletedAt) - Date.parse(left.deletedAt),
    );
  }, [
    deletedAgents,
    gt,
    state.agents,
    state.groups,
    state.groupRequests,
    state.messages,
    state.tasks,
  ]);

  const selectedKey = conversation === null ? null : `${conversation.kind}:${conversation.id}`;

  const chatMembers = isGroup ? members : agent === null ? [] : [agent];
  const chatLeader = isGroup ? leader : agent;
  const workflowScope = useMemo(
    () =>
      scopeWorkflowToConversation(isDeleted ? state : visibleState, {
        group: activeGroup,
        agent,
        members,
      }),
    [activeGroup, agent, isDeleted, members, state, visibleState],
  );
  const conversationMessages = conversation === null ? [] : (state.messages[conversation.id] ?? []);
  const conversationTasks = useMemo<ReadonlyArray<WorkspaceTask>>(() => {
    if (isGroup) {
      const ids = new Set(members.map((member) => member.id));
      return state.tasks.filter((task) => ids.has(task.agentId));
    }
    return agent === null ? [] : state.tasks.filter((task) => task.agentId === agent.id);
  }, [agent, isGroup, members, state.tasks]);

  const conversationEvents = useMemo(() => {
    if (isGroup) {
      const ids = new Set(members.map((member) => member.id));
      return activeGroup === null ? [] : groupActivityEvents(state.events, activeGroup.id, ids);
    }
    return state.events.filter((event) => event.agentId === null || event.agentId === agent?.id);
  }, [activeGroup, agent, isGroup, members, state.events]);

  const status: AgentStatus = isGroup
    ? teamStatus(members, state.groupRequests, state.tasks)
    : agent === null || agent === undefined
      ? "idle"
      : shownAgentStatus(agent, state.groupRequests);
  const teamFailed = isGroup
    ? members.filter((member) => shownAgentStatus(member, state.groupRequests) === "failed").length
    : 0;
  // Team Overview shows what each member is doing now: a stopped run waits for Continue (paused),
  // as in the header and the sidebar, not the stored "running".
  const overviewMembers = useMemo(
    () =>
      members.map((member) => {
        const shown = shownAgentStatus(member, state.groupRequests);
        return shown === member.status ? member : { ...member, status: shown };
      }),
    [members, state.groupRequests],
  );
  const favorite = activeGroup?.favorite ?? agent?.favorite ?? false;

  const openCreate = (search?: string) => {
    if (readOnly) return;
    navigate({ href: search === undefined ? "/agents/new" : `/agents/new?${search}` });
  };

  /** A team's settings open in their own create-style window. */
  const openTeamSettings = (groupId: string) => {
    if (readOnly) return;
    selectConversation({ kind: "group", id: groupId });
    navigate({ href: `/agents/teams/${groupId}/settings` });
  };

  const openSession = (agentId: string) => {
    const member = state.agents.find((candidate) => candidate.id === agentId);
    if (member?.threadId === undefined || member.groupId === null) return;
    // A session-to-session switch clears the old content for one short beat; opening the first
    // session (or clicking the open one) does not.
    if (viewedSessionAgentId !== null && viewedSessionAgentId !== agentId) {
      sessionOpening.begin();
    } else {
      sessionOpening.clear();
    }
    selectConversation({ kind: "group", id: member.groupId });
    setAgentSessionView(null);
    setViewedSessionAgentId(member.id);
    setMobilePane("chat");
  };
  const viewedSession = (() => {
    const viewed = state.agents.find((candidate) => candidate.id === viewedSessionAgentId);
    return viewed?.threadId === undefined || viewed.groupId !== activeGroup?.id
      ? null
      : { ...viewed, threadId: viewed.threadId };
  })();
  // The session's model control lists the models of the member's current provider (switching the
  // provider itself stays in Agent details), and the model is locked while the member is not idle.
  const sessionModel = useMemo(
    () =>
      viewedSession === null
        ? null
        : {
            models:
              providerOptions.find((option) => option.id === viewedSession.providerInstanceId)
                ?.models ?? [],
            locked: !canChangeAgentModel(viewedSession, state.tasks, state.groupRequests),
          },
    [providerOptions, state.groupRequests, state.tasks, viewedSession],
  );

  const viewedFailedRequest =
    viewedSession === null ? null : failedRequestForAgent(state, viewedSession.id);
  const retryableAgentIds = new Set(
    state.agents
      .filter((candidate) => failedRequestForAgent(state, candidate.id) !== null)
      .map((candidate) => candidate.id),
  );

  const openDesigner = () => {
    if (activeGroup === null) return;
    if (teamWorkflowLockReasonForGroup(workspace.state, activeGroup.id) !== null) return;
    setDesignerSnapshot(workflowSnapshot(workspace.state, activeGroup.id));
    setDesignerOpen(true);
  };
  const closeDesigner = (discard: boolean) => {
    const snapshot = designerSnapshot;
    const locked =
      activeGroup !== null &&
      teamWorkflowLockReasonForGroup(workspace.state, activeGroup.id) !== null;
    if (discard && snapshot !== null && !locked) {
      workspace.setState((current) => restoreWorkflow(current, snapshot));
    }
    setDesignerSnapshot(null);
    setDesignerOpen(false);
  };

  const selectRow = (row: ConversationRow) => {
    // A team or agent of another folder opens after the page switches to its project.
    if (row.projectKey !== undefined) {
      onSelectProject(row.projectKey, { kind: row.kind, id: row.id });
      return;
    }
    sessionOpening.clear();
    setViewedSessionAgentId(null);
    setAgentSessionView(null);
    selectConversation({ kind: row.kind, id: row.id });
    setMiddleTab("chat");
    setMobilePane("chat");
  };
  const openAgentSessionView = (agentId: string, view: AgentSessionView) => {
    sessionOpening.clear();
    setViewedSessionAgentId(null);
    selectConversation({ kind: "agent", id: agentId });
    setAgentSessionView(view);
    setMobilePane("chat");
  };
  // Read from the quiet shell, so the chat follows the full thread only while the agent waits.
  const agentShell = useQuietThreadShell(
    agent?.threadId === undefined
      ? null
      : scopeThreadRef(project.environmentId, agent.threadId as ThreadId),
  );
  const agentWaiting =
    agentShell !== null && (agentShell.hasPendingApprovals || agentShell.hasPendingUserInput);
  // A session the agent started and linked in its chat opens here, beside the chat.
  const openAgentSessionChip =
    agent === null || agent.profileId === undefined
      ? null
      : (ref: { readonly environmentId: string; readonly threadId: string }) => {
          const shell = appAtomRegistry.get(
            environmentThreadShells.quietThreadShellAtom(
              scopeThreadRef(ref.environmentId as EnvironmentId, ref.threadId as ThreadId),
            ),
          );
          if (shell === null || shell.agentProfileId !== agent.profileId) return false;
          openAgentSessionView(agent.id, {
            kind: "thread",
            environmentId: shell.environmentId,
            threadId: shell.id,
          });
          return true;
        };
  // A new session runs on the server that holds the agent's profile: this project's.
  const sessionProjects = projectChoices.filter(
    (choice) => choice.project.environmentId === project.environmentId,
  );
  const sessionProjectTitle = (shell: { environmentId: string; projectId: string }) =>
    projectChoices.find(
      (choice) =>
        choice.project.environmentId === shell.environmentId &&
        choice.project.id === shell.projectId,
    )?.title ?? null;

  /**
   * Agent details opens in the create form's window over the team view, on the Settings tab
   * unless a member row asked for another one. It stays open over the team overview panel.
   */
  const [agentDetails, setAgentDetails] = useState<{
    readonly agentId: string;
    readonly tab: InspectorTab;
  } | null>(null);
  const openAgentDetails = (agentId: string, tab: InspectorTab = "settings") => {
    if (readOnly) return;
    const target = state.agents.find((candidate) => candidate.id === agentId);
    if (target === undefined) return;
    selectConversation(
      target.groupId == null
        ? { kind: "agent", id: target.id }
        : { kind: "group", id: target.groupId },
    );
    setAgentDetails({ agentId, tab });
  };
  const syncAgentProfile = useSyncAgentProfile(project.environmentId);
  const openEditAgent = (agentId: string) => openAgentDetails(agentId, "settings");
  const detailsAgent =
    agentDetails === null
      ? null
      : (state.agents.find((candidate) => candidate.id === agentDetails.agentId) ?? null);

  /**
   * Undoes a team deletion. If the name was taken while it waited, the team comes back renamed
   * and the toast offers the rename dialog so the name can be tidied up.
   */
  const undoTeam = (id: string) => {
    const { renamedTo } = workspace.undoDeleteGroup(id);
    if (renamedTo === null) return;
    setRenameTeamId(id);
    toastManager.add({
      type: "success",
      title: gt('Restored as "{name}" because the name is in use.', { name: renamedTo }),
      actionProps: {
        children: gt("Rename"),
        onClick: () => setRenameTeamId(id),
      },
    });
  };

  /**
   * Moves the team to a project: same members, chats and tasks, working in the new folder.
   * Outside a team, or across environments, it only switches.
   */
  const moveTeamToProjectChoice = async (target: AgentsProjectChoice) => {
    const team = activeGroup;
    if (
      team === null ||
      isGroupDeleted(team) ||
      readOnly ||
      target.project.environmentId !== project.environmentId
    ) {
      onSelectProject(target.key);
      return;
    }
    // Adding a folder that is already this team's project changes nothing.
    if (target.project.id === project.id) return;
    const confirmed = await (requestConfirmDialog(
      gt(
        'Move "{team}" to {project}? It keeps its members, chats and tasks; members start new sessions in {path} on their next turn.',
        { team: team.name, project: target.title, path: target.subtitle },
      ),
    ) ?? false);
    if (!confirmed) return;
    const outcome = await workspace.moveTeamToProject(team.id, target.project.id);
    if (outcome === "moved") {
      onSelectProject(target.key, { kind: "group", id: team.id });
      return;
    }
    toastManager.add({
      type: "error",
      title:
        outcome === "team-running"
          ? gt("Stop the team's running members before moving it.")
          : gt("The team could not be moved."),
      ...(outcome === "team-running"
        ? {
            actionProps: {
              children: gt("Stop all"),
              onClick: () => workspace.stopTeam(team.id),
            },
          }
        : {}),
    });
  };

  /**
   * Picking another project in a team's chat moves the team there. Picking a folder that is
   * not a project yet adds it first, then moves the team in the same step.
   */
  const selectProjectForTeam = async (key: string) => {
    if (key === selectedProjectKey) return;
    const target = projectChoices.find((choice) => choice.key === key);
    if (target === undefined) {
      onSelectProject(key);
      return;
    }
    await moveTeamToProjectChoice(target);
  };

  /** Opens the add-project picker for this team's machine, then moves the team in. */
  const addProjectAndMoveTeam = async () => {
    const team = activeGroup;
    if (team === null || isGroupDeleted(team) || readOnly) return;
    const moveToAdded = (added: AddedProjectPath) => {
      void moveTeamToProjectChoice({
        key: agentsWorkspaceProjectKey({
          environmentId: added.environmentId,
          id: added.projectId,
        }),
        title: added.title,
        subtitle: added.workspaceRoot,
        project: { id: added.projectId, environmentId: added.environmentId },
      });
    };
    const picked = await openProjectFolder({
      environmentId: project.environmentId,
      openThread: false,
    });
    if (picked.kind === "added") {
      moveToAdded(picked);
      return;
    }
    // No native picker here; the dialog browses this machine's folders instead.
    if (picked.kind === "fallback") {
      openAddProjectDialogWith({
        environmentId: project.environmentId,
        openThread: false,
        onAdded: moveToAdded,
      });
    }
  };

  const deleteAgent = async (candidate: WorkspaceAgent) => {
    if (readOnly || candidate.groupId !== null) return;
    const confirmed = await (requestConfirmDialog(
      gt("Delete {name} and its tasks?", { name: candidate.name }),
      {
        variant: "destructive",
        initialFocus: "cancel",
      },
    ) ?? false);
    if (!confirmed) return;
    const before = state;
    workspace.removeAgents([candidate.id]);
    setDeletedAgents((current) => [
      ...current.filter((entry) => entry.agent.id !== candidate.id),
      { agent: candidate, before, deletedAt: new Date().toISOString() },
    ]);
    if (conversation?.kind === "agent" && conversation.id === candidate.id) {
      selectConversation(null);
    }
  };

  const undoDeleteAgent = (agentId: string) => {
    const entry = deletedAgents.find((candidate) => candidate.agent.id === agentId);
    if (entry === undefined) return;
    const { agent, before } = entry;
    let renamedTo: string | null = null;
    workspace.setState((current) => {
      const restored = restoreRemovedAgentWithFreeName(current, before, agent.id);
      renamedTo = restored.renamedTo;
      return restored.state;
    });
    setDeletedAgents((current) => current.filter((candidate) => candidate.agent.id !== agentId));
    if (renamedTo === null) return;
    toastManager.add({
      type: "success",
      title: gt('Restored as "{name}" because the name is in use.', { name: renamedTo }),
      actionProps: {
        children: gt("Rename"),
        onClick: () => openEditAgent(agent.id),
      },
    });
  };

  // Each deleted agent leaves "Recently deleted" when its undo window ends.
  useEffect(() => {
    if (deletedAgents.length === 0) return;
    const nextExpiry = Math.min(
      ...deletedAgents.map((entry) => Date.parse(entry.deletedAt) + AGENT_UNDO_TTL_MS),
    );
    const timer = setTimeout(
      () => {
        const now = Date.now();
        setDeletedAgents((current) =>
          current.filter((entry) => Date.parse(entry.deletedAt) + AGENT_UNDO_TTL_MS > now),
        );
      },
      Math.max(0, nextExpiry - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [deletedAgents]);

  /** Sends a task the deputy handed out to its member's session, as a team-chat request. */
  const sendTeamTask = (task: WorkspaceTask) => {
    if (readOnly || activeGroup === null) return;
    const member = members.find((candidate) => candidate.id === task.agentId);
    if (member === undefined) return;
    // The request starts synchronously; mark the task after so the start cannot overwrite it.
    void workspace.sendGroupRequest({
      groupId: activeGroup.id,
      agentId: member.id,
      text: `@${member.name} ${task.title}`,
    });
    workspace.setState((current) => ({
      ...current,
      tasks: current.tasks.map((candidate) =>
        candidate.id === task.id ? { ...candidate, status: "running" as const } : candidate,
      ),
    }));
  };

  const sendMessage = (text: string, preferredAgentId?: string) => {
    if (readOnly) return;
    if (conversation === null) return;
    if (isGroup && activeGroup !== null) {
      const route = routeMention(text, members, leader?.id ?? null, preferredAgentId ?? null);
      if (route.targetAgentId !== null) {
        // Waits the team's reply delay so several short messages go out as one request. The tag
        // that routed it is dropped: the chat shows who it went to.
        workspace.queueGroupMessage({
          groupId: activeGroup.id,
          agentId: route.targetAgentId,
          text: route.mention === null ? text : withoutLeadingMention(text, route.mention),
        });
      } else {
        // No member to run the request: keep the message in the channel without a recipient.
        workspace.addConversationMessage(activeGroup.id, {
          role: "user",
          text,
          recipientId: null,
        });
      }
      return;
    }
    if (agent !== null) {
      // The agent's own harness session answers in this chat, like a team request.
      void workspace.sendAgentMessage({ agentId: agent.id, text });
    }
  };

  const toggleFavorite = () => {
    if (readOnly) return;
    if (activeGroup !== null) {
      workspace.updateGroup(activeGroup.id, { favorite: !favorite });
    } else if (agent !== null) {
      workspace.updateAgent(agent.id, { favorite: !favorite });
    }
  };

  const confirmDeleteTeam = (deleteSessions: boolean) => {
    if (deleteTarget === null || readOnly) return;
    workspace.deleteGroup(deleteTarget.id, deleteSessions);
    if (deleteTarget.id === activeGroup?.id) setDesignerOpen(false);
    setDeleteTarget(null);
  };

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      const target = event.target;
      // A composer or dialog handles its own Escape (closing a mention picker); the page must
      // not also close the overview or jump back to the list underneath it.
      if (
        target instanceof HTMLElement &&
        (target.isContentEditable ||
          target.closest("input, textarea, select, [role='dialog'], [aria-modal='true']") !== null)
      ) {
        return;
      }
      if (overviewOpen) {
        setOverviewOpen(false);
      } else if (mobilePane === "chat") {
        setMobilePane("list");
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [mobilePane, overviewOpen]);

  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden bg-background text-foreground">
      <div className="relative flex h-full min-h-0">
        <div
          className={cn(
            "flex min-h-0 shrink-0 max-md:flex-1",
            shownMobilePane === "chat" && "max-md:hidden",
          )}
        >
          <AgentsConversationList
            rows={listRows}
            selectedKey={selectedKey}
            onSelect={selectRow}
            onNewAgent={() => openCreate("type=agent")}
            onNewTeam={() => openCreate("type=team")}
            environmentId={project.environmentId}
            onOpenSession={openSession}
            onPauseSession={(id) => {
              if (!readOnly) workspace.updateAgent(id, { status: "paused" });
            }}
            onResumeSession={(id) => {
              if (!readOnly) workspace.updateAgent(id, { status: "running" });
            }}
            deletedRows={deletedRows}
            onUndoDelete={
              readOnly
                ? undefined
                : (id) => {
                    if (deletedAgents.some((entry) => entry.agent.id === id)) undoDeleteAgent(id);
                    else undoTeam(id);
                  }
            }
            onEditAgent={readOnly ? undefined : openEditAgent}
            onDeleteAgent={
              readOnly
                ? undefined
                : (row) => {
                    const candidate = state.agents.find((agent) => agent.id === row.id);
                    if (candidate !== undefined) void deleteAgent(candidate);
                  }
            }
            onPinRow={
              readOnly
                ? undefined
                : (row) => {
                    if (row.kind === "group") {
                      workspace.updateGroup(row.id, { favorite: !row.favorite });
                    } else {
                      workspace.updateAgent(row.id, { favorite: !row.favorite });
                    }
                  }
            }
            onOpenOverview={(row) => {
              if (row.kind !== "group") return;
              selectConversation({ kind: "group", id: row.id });
              setOverviewOpen(true);
              setOverviewTab("members");
            }}
            onEditTeam={
              readOnly
                ? undefined
                : (row) => {
                    if (row.kind !== "group") return;
                    openTeamSettings(row.id);
                  }
            }
            onDissolveTeam={
              readOnly
                ? undefined
                : (row) => {
                    if (row.kind === "group") setDeleteTarget({ id: row.id, name: row.name });
                  }
            }
            onRemoveFromTeam={readOnly ? undefined : (id) => workspace.removeAgentFromTeam(id)}
            projectTitle={sessionProjectTitle}
            selectedSessionThreadId={
              agentSessionView?.kind === "thread" ? agentSessionView.threadId : null
            }
            onOpenAgentSession={(row, shell) =>
              openAgentSessionView(row.id, {
                kind: "thread",
                environmentId: shell.environmentId,
                threadId: shell.id,
              })
            }
            onNewAgentSession={
              readOnly ? undefined : (row) => openAgentSessionView(row.id, { kind: "new" })
            }
            readOnly={readOnly}
          />
        </div>

        <main
          className={cn(
            "flex min-h-0 min-w-0 flex-1 flex-col bg-background",
            shownMobilePane === "list" && "max-md:hidden",
          )}
        >
          {!workspace.canOperate ? (
            <div
              role="status"
              className="flex shrink-0 items-start gap-2 border-b border-warning/40 bg-warning-surface px-3 py-2 text-warning-foreground"
            >
              <LockIcon aria-hidden className="mt-0.5 size-4 shrink-0" />
              <div className="min-w-0">
                <p className="text-xs font-medium">
                  <T>Read-only</T>
                </p>
                <p className="text-3xs">
                  <T>
                    This session can view the workspace but cannot change it. Saving needs the
                    orchestrate permission.
                  </T>
                </p>
              </div>
            </div>
          ) : null}
          {workspace.saveError !== null ? (
            <div
              role="alert"
              className="flex shrink-0 items-start gap-2 border-b border-destructive/40 bg-destructive/10 px-3 py-2 text-destructive-foreground"
            >
              <CircleAlertIcon aria-hidden className="mt-0.5 size-4 shrink-0" />
              <div className="min-w-0 flex-1">
                <p className="text-xs font-medium">
                  <T>Changes are not being saved.</T>
                </p>
                {workspace.saveError.length > 0 ? (
                  <p className="break-words text-3xs">{workspace.saveError}</p>
                ) : null}
              </div>
              <Button
                size="xs"
                variant="outline"
                disabled={readOnly}
                onClick={() => void workspace.saveNow()}
              >
                <T>Retry saving</T>
              </Button>
            </div>
          ) : null}
          {conversation === null ? (
            <AgentLanding
              hasItems={
                state.agents.some((candidate) => candidate.groupId === null) ||
                state.groups.some((group) => !isGroupDeleted(group))
              }
              onCreateAgent={() => openCreate("type=agent")}
              onCreateTeam={() => openCreate("type=team")}
              onBrowse={() => openCreate("type=team&template=software-dev")}
              readOnly={readOnly}
            />
          ) : agentSessionView !== null && agent !== null ? (
            <AgentSessionPane
              agent={agent}
              view={agentSessionView}
              projects={sessionProjects}
              defaultProjectKey={selectedProjectKey}
              modelLabel={modelLabelForSlug(providerOptions, agent.providerInstanceId, agent.model)}
              onBack={() => openAgentChat(agent.id)}
              onStarted={(environmentId, threadId) =>
                setAgentSessionView({ kind: "thread", environmentId, threadId })
              }
              onLinkProfile={(profileId) => workspace.updateAgent(agent.id, { profileId })}
            />
          ) : (
            <>
              <header className="flex min-h-11 shrink-0 items-center gap-2 border-b border-border px-2.5">
                <Button
                  aria-label={gt("Back to agents")}
                  className="md:hidden"
                  size="icon-sm"
                  variant="ghost"
                  onClick={() => setMobilePane("list")}
                >
                  <ArrowLeftIcon className="size-4" />
                </Button>
                <AgentAvatar
                  name={isGroup ? (activeGroup?.name ?? "") : (agent?.name ?? "")}
                  color={activeGroup?.color ?? agent?.color ?? "var(--primary)"}
                  avatar={isGroup ? activeGroup?.avatar : agent?.avatar}
                  square={isGroup}
                />
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5">
                    <h2 className="truncate text-sm font-semibold">
                      {isGroup ? activeGroup?.name : agent?.name}
                    </h2>
                    <button
                      type="button"
                      aria-label={favorite ? gt("Unpin") : gt("Pin to top")}
                      aria-pressed={favorite}
                      disabled={readOnly}
                      className={cn(
                        "rounded p-0.5 transition-colors hover:bg-accent disabled:pointer-events-none disabled:opacity-50",
                        favorite ? "text-primary" : "text-muted-foreground",
                      )}
                      onClick={toggleFavorite}
                    >
                      <PinIcon className="size-3.5" fill={favorite ? "currentColor" : "none"} />
                    </button>
                  </div>
                  <p className="truncate text-3xs text-muted-foreground">
                    {isGroup
                      ? workflowScope.edges.length > 0
                        ? gt(
                            "{count, plural, one {{count} member} other {{count} members}} • follows a workflow",
                            { count: members.length },
                          )
                        : gt("{count, plural, one {{count} member} other {{count} members}}", {
                            count: members.length,
                          })
                      : [agent?.role, agent?.providerLabel].filter(Boolean).join(" • ")}
                  </p>
                </div>
                <StatusPill
                  status={status}
                  failedCount={teamFailed}
                  ariaLabel={gt("Show failed members")}
                  onClick={
                    isGroup && teamFailed > 0
                      ? () => {
                          setFailedMembersOnly(true);
                          setOverviewOpen(true);
                          setOverviewTab("members");
                        }
                      : undefined
                  }
                />
                <Button
                  aria-label={gt("Team members")}
                  aria-pressed={overviewOpen}
                  size="icon-sm"
                  variant="ghost"
                  onClick={() => {
                    setOverviewOpen(!overviewOpen);
                    setFailedMembersOnly(false);
                    if (isGroup) setOverviewTab("members");
                  }}
                >
                  <UsersIcon className="size-4" />
                </Button>
                <Button
                  aria-label={gt("Settings")}
                  size="icon-sm"
                  variant="ghost"
                  onClick={() => {
                    // A team you lead opens its settings in the create-style window.
                    if (isGroup && activeGroup?.ownerIsUser === true) {
                      openTeamSettings(activeGroup.id);
                      return;
                    }
                    setOverviewOpen(true);
                    // Another team sets its workflow in the overview.
                    if (isGroup) setOverviewTab("workflow");
                  }}
                >
                  <Settings2Icon className="size-4" />
                </Button>
                <Menu>
                  <MenuTrigger
                    render={
                      <Button aria-label={gt("More actions")} size="icon-sm" variant="ghost" />
                    }
                  >
                    <MoreHorizontalIcon className="size-4" />
                  </MenuTrigger>
                  <MenuPopup align="end">
                    {isDeleted && activeGroup !== null ? (
                      deletedExpired ? (
                        <MenuItem disabled>
                          <Undo2Icon className="size-3.5" />
                          <MenuItemLabel>{gt("Deletion window expired")}</MenuItemLabel>
                        </MenuItem>
                      ) : (
                        <MenuItem
                          onClick={() => {
                            undoTeam(activeGroup.id);
                          }}
                        >
                          <Undo2Icon className="size-3.5" />
                          <MenuItemLabel>{gt("Undo deletion")}</MenuItemLabel>
                        </MenuItem>
                      )
                    ) : (
                      <>
                        <MenuItem
                          disabled={readOnly}
                          onClick={() => {
                            if (activeGroup !== null) {
                              const parent =
                                agent?.id ?? activeGroup.deputyId ?? activeGroup.leaderId;
                              openCreate(
                                `type=agent&groupId=${activeGroup.id}${parent ? `&parent=${parent}` : ""}`,
                              );
                            } else {
                              openCreate("type=agent");
                            }
                          }}
                        >
                          <BotIcon className="size-3.5" />
                          <MenuItemLabel>{gt("New agent")}</MenuItemLabel>
                        </MenuItem>
                        {agent !== null ? (
                          <MenuItem
                            disabled={readOnly}
                            onClick={() => {
                              openEditAgent(agent.id);
                            }}
                          >
                            <PencilIcon className="size-3.5" />
                            <MenuItemLabel>{gt("Edit agent")}</MenuItemLabel>
                          </MenuItem>
                        ) : null}
                        {agent !== null ? (
                          <MenuItem
                            disabled={readOnly}
                            aria-pressed={agent.pausedByUser === true}
                            onClick={() => {
                              workspace.updateAgent(agent.id, {
                                pausedByUser: agent.pausedByUser !== true,
                              });
                            }}
                          >
                            {agent.pausedByUser === true ? (
                              <PlayIcon className="size-3.5" />
                            ) : (
                              <PauseIcon className="size-3.5" />
                            )}
                            <MenuItemLabel>
                              {agent.pausedByUser === true ? gt("Resume") : gt("Pause")}
                            </MenuItemLabel>
                          </MenuItem>
                        ) : null}
                        {agent !== null ? (
                          <MenuItem
                            disabled={readOnly}
                            onClick={() => {
                              workspace.duplicateAgents([agent.id]);
                            }}
                          >
                            <CopyIcon className="size-3.5" />
                            <MenuItemLabel>{gt("Duplicate")}</MenuItemLabel>
                          </MenuItem>
                        ) : null}
                        {viewedSession !== null && viewedFailedRequest !== null ? (
                          <MenuItem
                            disabled={readOnly}
                            onClick={() => {
                              void workspace.retryFailedRequest(viewedFailedRequest.id);
                            }}
                          >
                            <RotateCcwIcon className="size-3.5" />
                            <MenuItemLabel>{gt("Retry")}</MenuItemLabel>
                          </MenuItem>
                        ) : null}
                        <MenuSeparator />
                        <MenuItem
                          disabled={readOnly}
                          onClick={() => {
                            if (activeGroup !== null) {
                              setDeleteTarget({ id: activeGroup.id, name: activeGroup.name });
                            } else if (agent !== null) {
                              void deleteAgent(agent);
                            }
                          }}
                        >
                          <Trash2Icon className="size-3.5" />
                          <MenuItemLabel>{gt("Delete")}</MenuItemLabel>
                        </MenuItem>
                      </>
                    )}
                  </MenuPopup>
                </Menu>
              </header>

              {viewedSession !== null ? (
                <TeamSessionPane
                  key={viewedSession.id}
                  agent={viewedSession}
                  environmentId={project.environmentId}
                  cwd={project.workspaceRoot}
                  opening={sessionOpening.opening}
                  running={sessionRun(
                    activeGroup === null ? [] : workingMembers(state, activeGroup),
                    viewedSession.id,
                    (requestId) => void workspace.stopGroupRequest(requestId),
                  )}
                  providers={providers}
                  modelLocked={readOnly || (sessionModel?.locked ?? false)}
                  backup={backupModelBadge(state, viewedSession.id)}
                  access={{
                    agent: viewedSession,
                    group: activeGroup,
                    disabled: readOnly,
                    onChange: (patch) => workspace.updateAgent(viewedSession.id, patch),
                  }}
                  effort={{
                    value: viewedSession.effort,
                    disabled: readOnly,
                    onChange: (effort) => workspace.updateAgent(viewedSession.id, { effort }),
                  }}
                  onModelChange={(model) =>
                    readOnly
                      ? { changed: false, reason: "busy" }
                      : workspace.updateAgentModel(viewedSession.id, model)
                  }
                  onRetry={
                    readOnly || viewedFailedRequest === null
                      ? undefined
                      : () => void workspace.retryFailedRequest(viewedFailedRequest.id)
                  }
                  onBack={() => {
                    sessionOpening.clear();
                    setViewedSessionAgentId(null);
                    setMiddleTab("chat");
                  }}
                />
              ) : (
                <div className="flex h-9 shrink-0 items-center border-b border-border px-2">
                  <SegmentedTabs
                    className="min-w-0 flex-1"
                    fit
                    value={middleTab}
                    onChange={setMiddleTab}
                    tabs={conversationHeaderTabs({
                      labels: {
                        chat: isGroup ? gt("Team Chat") : gt("Chat"),
                        workflow: gt("Workflow"),
                        tasks: gt("Tasks"),
                      },
                      taskBadge: isGroup
                        ? conversationTasks.filter((task) => task.assignedBy !== undefined).length
                        : conversationTasks.length,
                    })}
                  />
                </div>
              )}

              {viewedSession === null && middleTab === "chat" ? (
                <ThreadChipOpenContext value={openAgentSessionChip}>
                  <TeamChat
                    key={selectedKey ?? "chat"}
                    draftKey={selectedKey ?? "chat"}
                    members={chatMembers}
                    cards={activeGroup === null ? undefined : boardCards(state, activeGroup.id)}
                    leader={chatLeader}
                    messages={conversationMessages}
                    hasOlder={
                      conversation === null ? false : workspace.hasOlderMessages(conversation.id)
                    }
                    onLoadOlder={
                      conversation === null
                        ? undefined
                        : () => workspace.loadOlderMessages(conversation.id)
                    }
                    onSendMessage={sendMessage}
                    onOpenTasks={() => setMiddleTab("tasks")}
                    onOpenAgent={
                      isDeleted
                        ? () => {}
                        : (id) => {
                            selectConversation({ kind: "agent", id });
                            setMiddleTab("chat");
                          }
                    }
                    onApplyMermaid={isGroup && !readOnly ? applyTeamMermaid : undefined}
                    onTaggedAgentChange={isDeleted ? undefined : (id) => workspace.selectOnly(id)}
                    readOnly={readOnly}
                    providers={providers}
                    environmentId={project.environmentId}
                    gitCwd={project.workspaceRoot}
                    showSkillsInSlashMenu={showSkillsInSlashMenu}
                    composerControls={
                      !isGroup && agent !== null ? (
                        <AgentModelControls
                          agent={agent}
                          providers={providers}
                          providerOptions={providerOptions}
                          environmentId={project.environmentId}
                          workspaceCwd={project.workspaceRoot}
                          modelLocked={
                            !canChangeAgentModel(agent, state.tasks, state.groupRequests)
                          }
                          disabled={readOnly}
                          onChange={(patch) => workspace.updateAgent(agent.id, patch)}
                        />
                      ) : undefined
                    }
                    footerControls={
                      !isGroup && agent !== null ? (
                        <AgentAccessMenu
                          executionMode={agent.executionMode}
                          disabled={readOnly}
                          onChange={(executionMode) =>
                            workspace.updateAgent(agent.id, { executionMode })
                          }
                        />
                      ) : undefined
                    }
                    replyDelay={
                      isGroup && activeGroup !== null && !readOnly
                        ? {
                            seconds: replyDelaySeconds(activeGroup),
                            onChange: (replyDelaySeconds) => {
                              workspace.updateGroup(activeGroup.id, { replyDelaySeconds });
                            },
                            deadline: groupBatchDeadline(workspace.state, activeGroup),
                            onSendNow: () => workspace.flushGroupBatches(activeGroup.id),
                            onUnsend: (messageId) =>
                              workspace.unsendGroupMessage(activeGroup.id, messageId),
                          }
                        : undefined
                    }
                    waitingAgent={
                      agent !== null && agent.threadId !== undefined && agentWaiting && !readOnly
                        ? { threadId: agent.threadId, name: agent.name }
                        : undefined
                    }
                    working={
                      isGroup && activeGroup !== null && !readOnly
                        ? {
                            members: workingMembers(workspace.state, activeGroup),
                            onStop: (requestId) => void workspace.stopGroupRequest(requestId),
                            onOpen: openSession,
                            onTogglePaused: (agentId) => {
                              const member = workspace.state.agents.find(
                                (candidate) => candidate.id === agentId,
                              );
                              if (member !== undefined) {
                                workspace.updateAgent(agentId, {
                                  pausedByUser: member.pausedByUser !== true,
                                });
                              }
                            },
                            onStopAll: () => workspace.stopTeam(activeGroup.id),
                          }
                        : undefined
                    }
                    interrupted={
                      isGroup && activeGroup !== null && !isDeleted
                        ? {
                            members: interruptedMembers(workspace.state, activeGroup),
                            onContinue: workspace.continueInterrupted,
                            onDismiss: workspace.dismissInterrupted,
                          }
                        : undefined
                    }
                    queue={
                      isGroup && activeGroup !== null
                        ? {
                            count: queuedTasks(visibleState.tasks, activeGroup.id).length,
                            onOpen: () => setMiddleTab("tasks"),
                          }
                        : undefined
                    }
                    deputyMode={
                      isGroup && activeGroup?.ownerIsUser === true && !readOnly
                        ? {
                            value: activeGroup.decidePolicy ?? "balanced",
                            onChange: (decidePolicy) =>
                              workspace.updateGroup(activeGroup.id, { decidePolicy }),
                          }
                        : undefined
                    }
                    teamAccess={
                      isGroup && activeGroup !== null && !readOnly
                        ? {
                            value: teamAccessState(members, activeGroup),
                            memberCount: members.length,
                            environmentId: project.environmentId,
                            // Every member follows the team from now on, so ones added later match.
                            onChange: (mode) => {
                              workspace.updateGroup(activeGroup.id, { defaultExecutionMode: mode });
                              for (const member of members) {
                                workspace.updateAgent(member.id, {
                                  executionMode: mode,
                                  followsTeamAccess: true,
                                });
                              }
                            },
                          }
                        : undefined
                    }
                    projectChoices={projectChoices}
                    selectedProjectKey={selectedProjectKey}
                    onSelectProject={(key) => void selectProjectForTeam(key)}
                    // Only a team moves between folders; a lone agent's chat just shows its folder.
                    projectLocked={!isGroup}
                    onAddProject={
                      isGroup && activeGroup !== null && !isGroupDeleted(activeGroup) && !readOnly
                        ? addProjectAndMoveTeam
                        : undefined
                    }
                  />
                </ThreadChipOpenContext>
              ) : null}

              {viewedSession === null && middleTab === "workflow" ? (
                <WorkflowCanvasPanel
                  key={selectedKey ?? "workflow"}
                  scope={workflowScope}
                  onOpenAgent={isDeleted ? () => {} : openAgentChat}
                  onDesignWorkflow={isGroup && !readOnly ? openDesigner : undefined}
                  workflowLockReason={workflowLockReason}
                  readOnly={readOnly}
                />
              ) : null}

              {viewedSession === null && middleTab === "tasks" ? (
                isGroup ? (
                  <>
                    <TeamProposalsPanel
                      proposals={visibleState.proposals ?? []}
                      members={members}
                      edges={visibleState.edges}
                      onApprove={workspace.approveProposal}
                      onReject={workspace.rejectProposal}
                      readOnly={readOnly}
                    />
                    <TeamTasksPanel
                      teamId={activeGroup?.id ?? null}
                      stoppedTaskIds={stoppedTaskIds(workspace.state)}
                      tasks={conversationTasks}
                      cards={activeGroup === null ? undefined : boardCards(state, activeGroup.id)}
                      members={members}
                      deputyName={leader?.name ?? null}
                      environmentId={project.environmentId}
                      onSendTask={sendTeamTask}
                      onCompleteTask={
                        readOnly ? undefined : (task) => workspace.completeTeamTask(task.id)
                      }
                      onReturnTask={
                        readOnly ? undefined : (task) => workspace.returnTeamCard(task.id)
                      }
                      managerId={leader?.id ?? null}
                      onQueueOps={
                        readOnly || activeGroup === null
                          ? undefined
                          : (ops) => void workspace.editTaskQueue(activeGroup.id, ops)
                      }
                      readOnly={readOnly}
                    />
                  </>
                ) : (
                  <TasksPanel tasks={conversationTasks} members={chatMembers} readOnly={readOnly} />
                )
              ) : null}
            </>
          )}
        </main>

        {overviewOpen && conversation !== null ? (
          <>
            <button
              type="button"
              aria-label={gt("Close overview")}
              className="absolute inset-0 z-20 bg-foreground/10 xl:hidden"
              onClick={() => setOverviewOpen(false)}
            />
            <div className="absolute inset-y-0 end-0 z-30 flex max-xl:shadow-2xl xl:static">
              <TeamOverview
                key={selectedKey}
                group={isGroup ? activeGroup : null}
                agent={isGroup ? null : agent}
                members={overviewMembers}
                leader={leader}
                teams={state.groups}
                edges={isDeleted ? state.edges : visibleState.edges}
                tasks={conversationTasks}
                events={conversationEvents}
                environmentId={project.environmentId}
                providerOptions={providerOptions}
                tab={overviewTab}
                onTabChange={setOverviewTab}
                failedOnly={failedMembersOnly}
                onFailedOnlyChange={setFailedMembersOnly}
                readOnly={readOnly}
                onUndoDelete={
                  isDeleted && activeGroup !== null && !deletedExpired
                    ? () => undoTeam(activeGroup.id)
                    : undefined
                }
                onClose={() => setOverviewOpen(false)}
                onOpenAgent={openAgentDetails}
                onUpdateAgent={
                  readOnly ? () => {} : (id, patch) => workspace.updateAgent(id, patch)
                }
                onUpdateGroup={
                  readOnly ? undefined : (id, patch) => workspace.updateGroup(id, patch)
                }
                onAddMembers={isGroup && !readOnly ? () => setAddMembersOpen(true) : undefined}
                onDesignWorkflow={isGroup && !readOnly ? openDesigner : undefined}
                workflowLockReason={workflowLockReason}
                onDissolveTeam={
                  isGroup && activeGroup !== null && !readOnly
                    ? () => setDeleteTarget({ id: activeGroup.id, name: activeGroup.name })
                    : undefined
                }
                onRemoveFromTeam={
                  isGroup && !readOnly ? (id) => workspace.removeAgentFromTeam(id) : undefined
                }
                onRetryAgent={
                  readOnly
                    ? undefined
                    : (id) => {
                        const failed = failedRequestForAgent(state, id);
                        if (failed !== null) void workspace.retryFailedRequest(failed.id);
                      }
                }
                onChangeModel={
                  readOnly ? undefined : (id, model) => workspace.updateAgentModel(id, model)
                }
                retryableAgentIds={retryableAgentIds}
              />
            </div>
          </>
        ) : null}

        {agentDetails === null ? null : (
          <AgentDetailsWindow
            open
            agent={state.agents.find((candidate) => candidate.id === agentDetails.agentId) ?? null}
            tab={agentDetails.tab}
            environmentId={project.environmentId}
            projectId={project.id}
            providerOptions={providerOptions}
            marketplaceItems={marketplace.items}
            marketplaceError={marketplace.error}
            marketplaceLoading={marketplace.loading}
            onRetryMarketplace={marketplace.refresh}
            tasks={state.tasks.filter((task) => task.agentId === agentDetails.agentId)}
            deleteDisabledReason={
              detailsAgent?.groupId != null
                ? gt("Remove this agent from its team first")
                : undefined
            }
            onDelete={() => {
              if (readOnly) return;
              setAgentDetails(null);
              if (detailsAgent !== null) void deleteAgent(detailsAgent);
            }}
            onTabChange={(tab) =>
              setAgentDetails((current) => (current === null ? null : { ...current, tab }))
            }
            onUpdate={(patch) => {
              if (readOnly) return;
              workspace.updateAgent(agentDetails.agentId, patch);
              if (detailsAgent !== null) void syncAgentProfile(detailsAgent, patch);
            }}
            onClose={() => setAgentDetails(null)}
            providers={providers}
            group={
              detailsAgent?.groupId == null
                ? null
                : (state.groups.find((candidate) => candidate.id === detailsAgent.groupId) ?? null)
            }
            parentOptions={visibleState.agents.filter(
              (candidate) =>
                candidate.id !== agentDetails.agentId &&
                (candidate.groupId ?? null) === (detailsAgent?.groupId ?? null),
            )}
          />
        )}
      </div>
      {activeGroup !== null && !readOnly ? (
        <>
          <WorkflowDesignerDialog
            open={designerOpen}
            onOpenChange={(open) => (open ? setDesignerOpen(true) : closeDesigner(false))}
            dirty={designerSnapshot !== null && workflowChanged(designerSnapshot, workspace.state)}
            onSave={() => closeDesigner(false)}
            onDiscard={() => closeDesigner(true)}
            teamName={activeGroup.name}
            checks={
              <TeamWorkflowChecks
                state={state}
                groupId={activeGroup.id}
                deputyId={activeGroup.deputyId ?? activeGroup.leaderId ?? leader?.id ?? null}
                harness={mermaidHarness}
              />
            }
            mermaid={
              <MermaidWorkflowPanel
                key={`${activeGroup.id}:${designerOpen}`}
                currentCode={workflowToMermaid(
                  members,
                  state.edges.filter(
                    (edge) =>
                      members.some((member) => member.id === edge.source) &&
                      members.some((member) => member.id === edge.target),
                  ),
                )}
                members={members}
                onApply={applyTeamMermaid}
                onAskDeputy={askDeputyToDesign}
                lockedReason={workflowLockReason}
                checkState={state}
                checkGroupId={activeGroup.id}
                checkDeputyId={activeGroup.deputyId ?? activeGroup.leaderId ?? leader?.id ?? null}
                checkHarness={mermaidHarness}
              />
            }
          >
            <LegacyWorkflowDesigner scope={workflowScope} />
          </WorkflowDesignerDialog>
          <AddTeamMembersDialog
            open={addMembersOpen}
            onOpenChange={setAddMembersOpen}
            teamName={activeGroup.name}
            agents={visibleState.agents}
            takenNames={visibleState.agents
              .filter((agent) => agent.groupId === activeGroup.id)
              .map((agent) => agent.name)}
            providerOptions={providerOptions}
            onAdd={(entries) => {
              const parent = activeGroup.deputyId ?? activeGroup.leaderId ?? leader?.id ?? null;
              const takenNames = visibleState.agents
                .filter((agent) => agent.groupId === activeGroup.id)
                .map((agent) => agent.name);
              for (const member of buildMembersForTeam(
                entries,
                visibleState.agents,
                parent,
                takenNames,
              )) {
                // A team with an access level set gives it to members added later.
                void workspace.addAgent({
                  ...member,
                  groupId: activeGroup.id,
                  ...(activeGroup.defaultExecutionMode === undefined
                    ? {}
                    : {
                        executionMode: activeGroup.defaultExecutionMode,
                        followsTeamAccess: true,
                      }),
                });
              }
            }}
          />
        </>
      ) : null}
      {renameTeam !== null ? (
        <EditTeamDialog
          key={renameTeam.id}
          group={renameTeam}
          teams={state.groups}
          open
          selectName
          onClose={() => setRenameTeamId(null)}
          onSave={(patch) => {
            workspace.updateGroup(renameTeam.id, patch);
            setRenameTeamId(null);
          }}
        />
      ) : null}
      <DeleteTeamDialog
        open={deleteTarget !== null}
        teamName={deleteTarget?.name ?? ""}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null);
        }}
        onConfirm={confirmDeleteTeam}
      />
    </SidebarInset>
  );
}

function TasksPanel({
  tasks,
  members,
  readOnly = false,
}: {
  tasks: ReadonlyArray<WorkspaceTask>;
  members: ReadonlyArray<{ id: string; name: string }>;
  readOnly?: boolean;
}) {
  const messages = useMessages();
  if (tasks.length === 0) {
    return (
      <div className="grid min-h-0 flex-1 place-items-center p-8 text-center">
        <div>
          <ListChecksIcon className="mx-auto size-7 text-muted-foreground" />
          <p className="mt-2 text-xs font-medium">
            <T>No tasks yet</T>
          </p>
          <p className="mt-1 text-3xs text-muted-foreground">
            <T>Start the conversation to create work for its agents.</T>
          </p>
          {readOnly ? (
            <p className="mt-2 text-3xs text-muted-foreground">
              <T>This team was deleted. Undo to restore its tasks.</T>
            </p>
          ) : null}
        </div>
      </div>
    );
  }
  return (
    <div
      className={cn(
        "min-h-0 flex-1 overflow-y-auto p-3",
        readOnly && "pointer-events-none opacity-60",
      )}
    >
      <div className="grid gap-3 md:grid-cols-2">
        {TASK_COLUMNS.map(([status, label]) => {
          const columnTasks = tasks.filter((task) => task.status === status);
          return (
            <div key={status} className="rounded-xl border border-border bg-card/40 p-2">
              <p className="mb-2 flex items-center justify-between px-1 text-3xs font-medium text-muted-foreground">
                <span>{messages(label)}</span>
                <span>{columnTasks.length}</span>
              </p>
              <div className="space-y-1.5">
                {columnTasks.length === 0 ? (
                  <p className="px-1 py-3 text-center text-4xs text-muted-foreground">
                    <T>Nothing here</T>
                  </p>
                ) : (
                  columnTasks.map((task) => (
                    <div
                      key={task.id}
                      className="rounded-lg border border-border bg-background p-2"
                    >
                      <p className="text-xs font-medium">{task.title}</p>
                      <p className="mt-0.5 text-4xs text-muted-foreground">
                        {members.find((member) => member.id === task.agentId)?.name ?? task.agentId}
                      </p>
                      <div className="mt-1.5 h-1 overflow-hidden rounded-full bg-muted">
                        <div
                          className="h-full rounded-full bg-primary"
                          style={{ width: `${task.progress}%` }}
                        />
                      </div>
                    </div>
                  ))
                )}
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}

/** The drag-and-drop workflow canvas for the selected team or agent. */
export function WorkflowCanvasPanel({
  scope,
  onOpenAgent,
  onDesignWorkflow,
  workflowLockReason = null,
  readOnly = false,
}: {
  scope: AgentsWorkspaceState;
  onOpenAgent: (id: string) => void;
  onDesignWorkflow?: (() => void) | undefined;
  /** Why the workflow cannot be edited while the team works; null when it can. */
  workflowLockReason?: string | null;
  readOnly?: boolean;
}) {
  const gt = useGT();
  const messages = useMessages();
  const { workspace, providerOptions } = useAgentsWorkspaceContext();
  const canvasRef = useRef<AgentCanvasHandle | null>(null);
  const workflowLockId = useId();
  const workflowLocked = workflowLockReason !== null;
  const lockText = workflowLockReason === null ? null : messages(workflowLockReason);
  const canvas = (
    <AgentCanvas
      ref={canvasRef}
      state={scope}
      providerOptions={providerOptions}
      selectedIds={workspace.selectedIds}
      activeAgentId={workspace.activeAgentId}
      connectMode={workflowLocked ? false : workspace.connectMode}
      dependenciesOnly={workspace.showDependenciesOnly}
      onClearSelection={() => workspace.selectOnly(null)}
      onConnect={(source, target) => {
        if (workflowLocked) return;
        if (source.length > 0 && target.length > 0) {
          workspace.addEdge(source, target, "delegation");
        }
      }}
      onDeleteEdge={workflowLocked ? () => {} : workspace.removeEdge}
      onMoveAgent={workflowLocked ? () => {} : (id, x, y) => workspace.updateAgent(id, { x, y })}
      onOpenAgent={onOpenAgent}
      onSelect={workspace.toggleSelected}
      onSetViewport={workspace.setViewport}
      onToggleGroup={
        workflowLocked
          ? () => {}
          : (id) => {
              const group = scope.groups.find((candidate) => candidate.id === id);
              if (group) workspace.updateGroup(id, { collapsed: !group.collapsed });
            }
      }
    />
  );
  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      {scope.agents.length === 0 ? (
        <div className="grid min-h-0 flex-1 place-items-center p-8 text-center">
          <div className="max-w-sm">
            <WorkflowIcon className="mx-auto size-8 text-muted-foreground" />
            <h3 className="mt-3 text-sm font-semibold text-foreground">
              <T>No workflow yet</T>
            </h3>
            <p className="mt-1 text-xs text-muted-foreground">
              {readOnly ? (
                <T>This workflow cannot be edited in this session.</T>
              ) : (
                <T>Design a workflow to connect this team&apos;s agents.</T>
              )}
            </p>
            {readOnly || onDesignWorkflow === undefined ? null : (
              <>
                <Button
                  className="mt-4"
                  size="sm"
                  disabled={workflowLocked}
                  aria-describedby={lockText === null ? undefined : workflowLockId}
                  title={lockText ?? undefined}
                  onClick={onDesignWorkflow}
                >
                  <WorkflowIcon className="size-3.5" />
                  <T>Design workflow</T>
                </Button>
                {lockText === null ? null : (
                  <p id={workflowLockId} className="mt-2 text-3xs text-muted-foreground">
                    {lockText}
                  </p>
                )}
              </>
            )}
          </div>
        </div>
      ) : (
        <>
          {readOnly ? (
            <div className="pointer-events-none flex min-h-0 flex-1 flex-col opacity-60">
              {canvas}
            </div>
          ) : (
            canvas
          )}
          {readOnly ? (
            <div className="pointer-events-none absolute start-2 top-2 rounded-md border border-border bg-background/90 px-2 py-0.5 text-3xs text-muted-foreground backdrop-blur">
              <T>Read-only</T>
            </div>
          ) : workflowLocked ? (
            <div
              id={workflowLockId}
              role="status"
              className="pointer-events-none absolute start-2 top-2 max-w-[320px] rounded-md border border-border bg-background/90 px-2 py-1 text-3xs leading-relaxed text-muted-foreground backdrop-blur"
            >
              <div className="font-medium text-foreground">
                <T>Running: editing is paused</T>
              </div>
              <div>{lockText}</div>
            </div>
          ) : null}
          {readOnly ? null : (
            <div className="absolute end-2 top-2 flex items-center gap-1 rounded-lg border border-border bg-background/90 p-0.5 backdrop-blur">
              <Button
                aria-label={gt("Connect agents")}
                aria-describedby={lockText === null ? undefined : workflowLockId}
                disabled={workflowLocked}
                title={lockText ?? undefined}
                size="icon-sm"
                variant={workspace.connectMode ? "secondary" : "ghost"}
                onClick={() => workspace.setConnectMode(!workspace.connectMode)}
              >
                <WorkflowIcon className="size-3.5" />
              </Button>
              <Button
                aria-label={gt("Fit workflow")}
                size="icon-sm"
                variant="ghost"
                onClick={() => canvasRef.current?.fit()}
              >
                <MaximizeIcon className="size-3.5" />
              </Button>
              <Button
                aria-label={gt("Zoom out")}
                size="icon-sm"
                variant="ghost"
                onClick={() => canvasRef.current?.zoomOut()}
              >
                <ZoomOutIcon className="size-3.5" />
              </Button>
              <span className="w-8 text-center text-4xs text-muted-foreground">
                {Math.round(scope.viewport.zoom * 100)}%
              </span>
              <Button
                aria-label={gt("Zoom in")}
                size="icon-sm"
                variant="ghost"
                onClick={() => canvasRef.current?.zoomIn()}
              >
                <ZoomInIcon className="size-3.5" />
              </Button>
            </div>
          )}
        </>
      )}
    </div>
  );
}
