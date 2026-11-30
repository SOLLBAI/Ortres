/* oxlint-disable t3code/no-manual-memo, t3code/no-unreasoned-state-sync, shadcn/no-restyle -- The orchestration workspace derives conversations from live orchestration state. */
import { Outlet, useNavigate } from "@tanstack/react-router";
import { msg, T, useGT, useMessages } from "gt-react";
import {
  ActivityIcon,
  ArrowLeftIcon,
  BotIcon,
  CirclePlayIcon,
  CopyIcon,
  Settings2Icon,
  ListChecksIcon,
  MaximizeIcon,
  MoreHorizontalIcon,
  StarIcon,
  Trash2Icon,
  UsersIcon,
  ZoomInIcon,
  ZoomOutIcon,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { useMediaQuery } from "~/hooks/useMediaQuery";
import { cn } from "~/lib/utils";
import { useProjects } from "~/state/entities";
import { useEnvironmentProviders } from "~/state/environments";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuItemLabel, MenuPopup, MenuSeparator, MenuTrigger } from "../ui/menu";
import { SidebarInset } from "../ui/sidebar";
import { AgentsConversationList, type ConversationRow } from "./AgentsConversationList";
import { AgentsWorkspaceProvider, useAgentsWorkspaceContext } from "./AgentsWorkspaceContext";
import { AgentCanvas, type AgentCanvasHandle } from "./AgentCanvas";
import { startAgents } from "./orchestration";
import { TeamChat } from "./TeamChat";
import { TeamOverview } from "./TeamOverview";
import { AgentAvatar, PipelineStrip, SegmentedTabs, StatusPill } from "./WorkspaceChrome";
import { AGENT_STATUS_TONES, type AgentStatus } from "./types";
import type { WorkspaceTask } from "./types";
import { derivePipeline, routeMention, teamStatus, teamTaskCount } from "./workspaceChat";
import type { WorkspaceTemplate } from "./workspaceTemplates";

type MiddleTab = "chat" | "workflow" | "tasks" | "activity";
type MobilePane = "list" | "chat";

const TASK_COLUMNS = [
  ["queued", msg("Queued")],
  ["running", msg("In progress")],
  ["completed", msg("Completed")],
  ["failed", msg("Failed")],
] as const;

export function AgentsWorkspacePage() {
  const projects = useProjects();
  const providersByEnvironment = useEnvironmentProviders();
  const project = projects[0] ?? null;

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

  const providers = providersByEnvironment.get(project.environmentId) ?? [];
  return (
    <AgentsWorkspaceProvider project={project} providers={providers}>
      <AgentsWorkspaceLayout />
      <Outlet />
    </AgentsWorkspaceProvider>
  );
}

function AgentsWorkspaceLayout() {
  const gt = useGT();
  const navigate = useNavigate();
  const isWide = useMediaQuery("xl");
  const canvasRef = useRef<AgentCanvasHandle | null>(null);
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
  const [middleTab, setMiddleTab] = useState<MiddleTab>("chat");
  const [mobilePane, setMobilePane] = useState<MobilePane>("list");
  const [overviewPreference, setOverviewPreference] = useState<boolean | null>(null);
  const overviewOpen = overviewPreference ?? isWide;

  const agent =
    conversation?.kind === "agent"
      ? (state.agents.find((candidate) => candidate.id === conversation.id) ?? null)
      : null;
  const isGroup = activeGroup !== null;

  const rows = useMemo<ReadonlyArray<ConversationRow>>(() => {
    const groupRows = state.groups.map((group) => {
      const groupMembers = state.agents.filter((candidate) => candidate.groupId === group.id);
      const taskCount = teamTaskCount(groupMembers, state.tasks);
      return {
        key: `group:${group.id}`,
        kind: "group" as const,
        id: group.id,
        name: group.name,
        subtitle: `${groupMembers.length} ${gt("members")} • ${taskCount} ${gt("tasks")}`,
        color: group.color,
        status: teamStatus(groupMembers),
        favorite: group.favorite ?? false,
      };
    });
    const agentRows = state.agents
      .filter((candidate) => candidate.groupId === null)
      .map((candidate) => ({
        key: `agent:${candidate.id}`,
        kind: "agent" as const,
        id: candidate.id,
        name: candidate.name,
        subtitle: `${candidate.role} • ${candidate.providerLabel}`,
        color: candidate.color,
        status: candidate.status,
        favorite: candidate.favorite ?? false,
      }));
    return [...groupRows, ...agentRows];
  }, [gt, state.agents, state.groups, state.tasks]);

  const selectedKey = conversation === null ? null : `${conversation.kind}:${conversation.id}`;

  const chatMembers = isGroup ? members : agent === null ? [] : [agent];
  const chatLeader = isGroup ? leader : agent;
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
      return state.events.filter((event) => event.agentId === null || ids.has(event.agentId));
    }
    return state.events.filter((event) => event.agentId === null || event.agentId === agent?.id);
  }, [agent, isGroup, members, state.events]);

  const status: AgentStatus = isGroup ? teamStatus(members) : (agent?.status ?? "idle");
  const favorite = activeGroup?.favorite ?? agent?.favorite ?? false;
  const pipelines = isGroup ? derivePipeline(members, state.edges) : [];

  const openCreate = (search?: string) => {
    navigate({ href: search === undefined ? "/agents/new" : `/agents/new?${search}` });
  };

  const openTemplate = (template: WorkspaceTemplate) => {
    openCreate(`type=${template.kind}&template=${template.id}`);
  };

  const selectRow = (row: ConversationRow) => {
    selectConversation({ kind: row.kind, id: row.id });
    setMiddleTab("chat");
    setMobilePane("chat");
  };

  const sendMessage = (text: string) => {
    if (conversation === null) return;
    if (isGroup && activeGroup !== null) {
      const route = routeMention(text, members, leader?.id ?? null);
      workspace.addConversationMessage(activeGroup.id, {
        role: "user",
        text,
        recipientId: route.targetAgentId,
      });
      return;
    }
    if (agent !== null) {
      workspace.addConversationMessage(agent.id, {
        role: "user",
        text,
        recipientId: agent.id,
      });
      workspace.addConversationMessage(agent.id, {
        role: "system",
        text: gt("Instruction queued. The agent will apply it on its next step."),
      });
    }
  };

  const toggleFavorite = () => {
    if (activeGroup !== null) {
      workspace.updateGroup(activeGroup.id, { favorite: !favorite });
    } else if (agent !== null) {
      workspace.updateAgent(agent.id, { favorite: !favorite });
    }
  };

  const runConversation = () => {
    const ids = isGroup ? members.map((member) => member.id) : agent === null ? [] : [agent.id];
    if (ids.length > 0) workspace.setState((current) => startAgents(current, ids));
  };

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (overviewOpen) {
        setOverviewPreference(false);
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
        <div className={cn("flex min-h-0 shrink-0", mobilePane === "chat" && "max-md:hidden")}>
          <AgentsConversationList
            rows={rows}
            selectedKey={selectedKey}
            onSelect={selectRow}
            onNewAgent={() => openCreate("type=agent")}
            onNewTeam={() => openCreate("type=team")}
            onUseTemplate={openTemplate}
            onViewAllTemplates={() => openCreate("type=team")}
          />
        </div>

        <main
          className={cn(
            "flex min-h-0 min-w-0 flex-1 flex-col bg-background",
            mobilePane === "list" && "max-md:hidden",
          )}
        >
          {conversation === null ? (
            <EmptyWorkspace
              onCreate={() => openCreate("type=team")}
              onBrowse={() => openCreate("type=team&template=software-dev")}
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
                  square={isGroup}
                />
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5">
                    <h2 className="truncate text-sm font-semibold">
                      {isGroup ? activeGroup?.name : agent?.name}
                    </h2>
                    <button
                      type="button"
                      aria-label={favorite ? gt("Remove from favourites") : gt("Add to favourites")}
                      aria-pressed={favorite}
                      className={cn(
                        "rounded p-0.5 transition-colors hover:bg-accent",
                        favorite ? "text-primary" : "text-muted-foreground",
                      )}
                      onClick={toggleFavorite}
                    >
                      <StarIcon className="size-3.5" fill={favorite ? "currentColor" : "none"} />
                    </button>
                  </div>
                  <p className="truncate text-3xs text-muted-foreground">
                    {isGroup
                      ? `${members.length} ${gt("members")} • ${
                          state.edges.length > 0 ? gt("Structured Team") : gt("Team")
                        }`
                      : `${agent?.role ?? ""} • ${agent?.providerLabel ?? ""}`}
                  </p>
                </div>
                <StatusPill status={status} />
                <Button
                  aria-label={gt("Team members")}
                  aria-pressed={overviewOpen}
                  size="icon-sm"
                  variant="ghost"
                  onClick={() => setOverviewPreference(!overviewOpen)}
                >
                  <UsersIcon className="size-4" />
                </Button>
                <Button
                  aria-label={gt("Settings")}
                  size="icon-sm"
                  variant="ghost"
                  onClick={() => setOverviewPreference(true)}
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
                    <MenuItem
                      onClick={() => {
                        if (agent !== null) openCreate(`parent=${agent.id}`);
                        else openCreate("type=agent");
                      }}
                    >
                      <BotIcon className="size-3.5" />
                      <MenuItemLabel>{gt("New agent")}</MenuItemLabel>
                    </MenuItem>
                    {agent !== null ? (
                      <MenuItem
                        onClick={() => {
                          workspace.duplicateAgents([agent.id]);
                        }}
                      >
                        <CopyIcon className="size-3.5" />
                        <MenuItemLabel>{gt("Duplicate")}</MenuItemLabel>
                      </MenuItem>
                    ) : null}
                    <MenuSeparator />
                    <MenuItem
                      onClick={() => {
                        if (activeGroup !== null) {
                          workspace.removeGroup(activeGroup.id);
                          selectConversation(null);
                        } else if (agent !== null) {
                          workspace.removeAgents([agent.id]);
                          selectConversation(null);
                        }
                      }}
                    >
                      <Trash2Icon className="size-3.5" />
                      <MenuItemLabel>{gt("Delete")}</MenuItemLabel>
                    </MenuItem>
                  </MenuPopup>
                </Menu>
              </header>

              <div className="flex h-9 shrink-0 items-center border-b border-border px-2">
                <SegmentedTabs
                  className="max-w-xl"
                  value={middleTab}
                  onChange={setMiddleTab}
                  tabs={[
                    { id: "chat", label: isGroup ? gt("Team Chat") : gt("Chat") },
                    { id: "workflow", label: gt("Workflow") },
                    { id: "tasks", label: gt("Tasks"), badge: conversationTasks.length },
                    { id: "activity", label: gt("Activity") },
                  ]}
                />
              </div>

              {middleTab === "chat" ? (
                <>
                  {isGroup ? <PipelineStrip stages={pipelines} /> : null}
                  <TeamChat
                    members={chatMembers}
                    leader={chatLeader}
                    messages={conversationMessages}
                    onSendMessage={sendMessage}
                    onOpenTasks={() => setMiddleTab("tasks")}
                    onOpenAgent={(id) => {
                      selectConversation({ kind: "agent", id });
                      setMiddleTab("chat");
                    }}
                  />
                </>
              ) : null}

              {middleTab === "workflow" ? (
                <div className="relative min-h-0 flex-1">
                  <AgentCanvas
                    ref={canvasRef}
                    state={state}
                    selectedIds={workspace.selectedIds}
                    activeAgentId={workspace.activeAgentId}
                    connectMode={workspace.connectMode}
                    dependenciesOnly={workspace.showDependenciesOnly}
                    onClearSelection={() => workspace.selectOnly(null)}
                    onConnect={(source, target) => {
                      if (source.length > 0 && target.length > 0) {
                        workspace.addEdge(source, target, "delegation");
                      }
                    }}
                    onDeleteEdge={workspace.removeEdge}
                    onMoveAgent={(id, x, y) => workspace.updateAgent(id, { x, y })}
                    onOpenAgent={(id) => {
                      selectConversation({ kind: "agent", id });
                      setMiddleTab("chat");
                    }}
                    onPauseAgent={(id) => workspace.updateAgent(id, { status: "paused" })}
                    onRunAgent={(id) => {
                      workspace.setState((current) => startAgents(current, [id]));
                    }}
                    onSelect={workspace.toggleSelected}
                    onSetViewport={workspace.setViewport}
                    onToggleGroup={(id) => {
                      const group = state.groups.find((candidate) => candidate.id === id);
                      if (group) workspace.updateGroup(id, { collapsed: !group.collapsed });
                    }}
                  />
                  <div className="absolute end-2 top-2 flex items-center gap-1 rounded-lg border border-border bg-background/90 p-0.5 backdrop-blur">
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
                      {Math.round(state.viewport.zoom * 100)}%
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
                </div>
              ) : null}

              {middleTab === "tasks" ? (
                <TasksPanel
                  tasks={conversationTasks}
                  members={chatMembers}
                  onRun={runConversation}
                />
              ) : null}

              {middleTab === "activity" ? (
                <ActivityPanel events={conversationEvents} members={chatMembers} />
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
              onClick={() => setOverviewPreference(false)}
            />
            <div className="absolute inset-y-0 end-0 z-30 flex max-xl:shadow-2xl xl:static">
              <TeamOverview
                key={selectedKey}
                group={isGroup ? activeGroup : null}
                agent={isGroup ? null : agent}
                members={members}
                leader={leader}
                edges={state.edges}
                tasks={conversationTasks}
                events={conversationEvents}
                messageLog={state.messages}
                projectTitle={project.title}
                workspaceRoot={project.workspaceRoot}
                providerOptions={providerOptions}
                marketplaceItems={marketplace.items}
                inspectorTab={workspace.inspectorTab}
                inspectorAgent={isGroup ? leader : agent}
                onClose={() => setOverviewPreference(false)}
                onSetInspectorTab={workspace.setInspectorTab}
                onUpdateAgent={(id, patch) => workspace.updateAgent(id, patch)}
                onAddMessage={(id, text) => {
                  workspace.addMessage(id, text, "user");
                  workspace.addMessage(
                    id,
                    gt("Instruction queued. The agent will apply it on its next step."),
                    "system",
                  );
                }}
                onAddChild={(id) => openCreate(`parent=${id}`)}
                onDelete={(id) => {
                  workspace.removeAgents([id]);
                  selectConversation(null);
                }}
                onPause={(id) => workspace.updateAgent(id, { status: "paused" })}
                onRun={(id) => {
                  workspace.setState((current) => startAgents(current, [id]));
                }}
              />
            </div>
          </>
        ) : null}
      </div>
    </SidebarInset>
  );
}

function EmptyWorkspace({ onCreate, onBrowse }: { onCreate: () => void; onBrowse: () => void }) {
  const gt = useGT();
  return (
    <div className="grid min-h-0 flex-1 place-items-center p-8 text-center">
      <div className="max-w-sm">
        <UsersIcon className="mx-auto size-8 text-muted-foreground" />
        <h2 className="mt-3 text-lg font-semibold">
          <T>No agents yet</T>
        </h2>
        <p className="mt-1 text-sm text-muted-foreground">
          <T>Create an agent or start from a team template to begin.</T>
        </p>
        <div className="mt-4 flex items-center justify-center gap-2">
          <Button size="sm" onClick={onCreate}>
            <UsersIcon className="size-3.5" />
            {gt("Create a team")}
          </Button>
          <Button size="sm" variant="outline" onClick={onBrowse}>
            {gt("Browse templates")}
          </Button>
        </div>
      </div>
    </div>
  );
}

function TasksPanel({
  tasks,
  members,
  onRun,
}: {
  tasks: ReadonlyArray<WorkspaceTask>;
  members: ReadonlyArray<{ id: string; name: string }>;
  onRun: () => void;
}) {
  const gt = useGT();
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
          <Button className="mt-3" size="sm" onClick={onRun}>
            <CirclePlayIcon className="size-3.5" />
            {gt("Start")}
          </Button>
        </div>
      </div>
    );
  }
  return (
    <div className="min-h-0 flex-1 overflow-y-auto p-3">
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

function ActivityPanel({
  events,
  members,
}: {
  events: ReadonlyArray<{
    id: string;
    text: string;
    tone: "info" | "success" | "warning" | "error";
    agentId: string | null;
    at: string;
  }>;
  members: ReadonlyArray<{ id: string; name: string; color: string }>;
}) {
  const gt = useGT();
  if (events.length === 0) {
    return (
      <div className="grid min-h-0 flex-1 place-items-center text-center text-muted-foreground">
        <div>
          <ActivityIcon className="mx-auto size-7" />
          <p className="mt-2 text-xs">
            <T>No activity yet</T>
          </p>
        </div>
      </div>
    );
  }
  return (
    <div className="min-h-0 flex-1 overflow-y-auto p-3">
      <ol className="relative ms-3 border-s border-border">
        {[...events].reverse().map((event) => {
          const member = members.find((candidate) => candidate.id === event.agentId);
          return (
            <li key={event.id} className="ms-3 pb-3">
              <span
                className="absolute -start-1.5 mt-1 size-2.5 rounded-full border-2 border-background"
                style={{
                  backgroundColor:
                    event.tone === "error"
                      ? AGENT_STATUS_TONES.failed
                      : event.tone === "success"
                        ? AGENT_STATUS_TONES.completed
                        : AGENT_STATUS_TONES.running,
                }}
              />
              <p className="text-xs">{event.text}</p>
              <p className="mt-0.5 text-4xs text-muted-foreground">
                {member?.name ?? gt("Workspace")} · {new Date(event.at).toLocaleTimeString()}
              </p>
            </li>
          );
        })}
      </ol>
    </div>
  );
}
