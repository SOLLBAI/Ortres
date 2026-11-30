/* oxlint-disable t3code/no-manual-memo, t3code/no-unreasoned-state-sync, shadcn/no-arbitrary-values, shadcn/no-restyle, shadcn/no-raw-colors -- The orchestration workspace has its own dark density and data-driven colors. */
import {
  BotIcon,
  CirclePauseIcon,
  CirclePlayIcon,
  CopyIcon,
  ExpandIcon,
  GitBranchIcon,
  LayoutGridIcon,
  Link2Icon,
  ListTodoIcon,
  MaximizeIcon,
  MinimizeIcon,
  PlusIcon,
  RotateCcwIcon,
  SearchIcon,
  ShrinkIcon,
  Trash2Icon,
  UsersIcon,
  WaypointsIcon,
  ZoomInIcon,
  ZoomOutIcon,
} from "lucide-react";
import { msg, T, useGT } from "gt-react";
import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";

import { isElectron } from "~/env";
import { useProjects } from "~/state/entities";
import { useEnvironmentProviders } from "~/state/environments";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { SidebarInset } from "../ui/sidebar";
import { AgentCanvas, type AgentCanvasHandle } from "./AgentCanvas";
import { AgentInspector } from "./AgentInspector";
import { CreateAgentDialog } from "./CreateAgentDialog";
import { startAgents } from "./orchestration";
import { AGENT_STATUS_TONES, ROLE_COLORS, type WorkspaceAgent } from "./types";
import { useAgentsWorkspace, type InspectorTab } from "./useAgentsWorkspace";
import { createAgent, nodePosition } from "./workspaceData";
import { useMarketplaceCatalog } from "../marketplace/useMarketplaceCatalog";
import { WorkspacePageHeader } from "../WorkspacePageHeader";

type WorkspaceProject = ReturnType<typeof useProjects>[number];

const PANEL_BORDER = "1px solid rgba(255,255,255,0.08)";

function Stat({ label, value, tone }: { label: string; value: number; tone?: string }) {
  return (
    <div className="rounded-lg border border-white/8 bg-white/[0.03] px-2 py-1.5">
      <p className="text-4xs uppercase tracking-widest text-white/40">{label}</p>
      <p className="text-sm font-semibold" style={{ color: tone ?? "#dbe4f5" }}>
        {value}
      </p>
    </div>
  );
}

function ToolButton({
  active,
  children,
  disabled,
  label,
  onClick,
}: {
  active?: boolean;
  children: React.ReactNode;
  disabled?: boolean;
  label: string;
  onClick: () => void;
}) {
  return (
    <Button
      aria-pressed={active}
      disabled={disabled}
      size="xs"
      variant={active ? "secondary" : "outline"}
      onClick={onClick}
    >
      {children}
      <span className="hidden lg:inline">{label}</span>
    </Button>
  );
}

export function AgentsWorkspacePage() {
  const projects = useProjects();
  const providersByEnvironment = useEnvironmentProviders();
  const [projectId, setProjectId] = useState(projects[0]?.id ?? "");
  const project = projects.find((candidate) => candidate.id === projectId) ?? projects[0] ?? null;

  if (project === null) {
    return (
      <SidebarInset className="h-dvh min-h-0 overflow-hidden">
        <div className="grid h-full place-items-center bg-[#070b16] p-8 text-white">
          <div className="max-w-sm text-center">
            <BotIcon className="mx-auto size-8 text-white/40" />
            <h1 className="mt-3 text-lg font-semibold">
              <T>Agent workspace</T>
            </h1>
            <p className="mt-1 text-sm text-white/50">
              <T>Add a project to start designing your AI team.</T>
            </p>
          </div>
        </div>
      </SidebarInset>
    );
  }

  const providers = providersByEnvironment.get(project.environmentId) ?? [];
  return (
    <AgentsWorkspace
      key={project.id}
      project={project}
      projects={projects}
      providers={providers}
      onProjectChange={setProjectId}
    />
  );
}

function AgentsWorkspace({
  project,
  projects,
  providers,
  onProjectChange,
}: {
  project: WorkspaceProject;
  projects: ReadonlyArray<WorkspaceProject>;
  providers: ReadonlyArray<{
    instanceId: string;
    displayName?: string | undefined;
    enabled: boolean;
    models: ReadonlyArray<{ slug: string }>;
  }>;
  onProjectChange: (projectId: string) => void;
}) {
  const gt = useGT();
  const canvasRef = useRef<AgentCanvasHandle | null>(null);
  const [query, setQuery] = useState("");
  const [createOpen, setCreateOpen] = useState(false);
  const [createParentId, setCreateParentId] = useState<string | null>(null);
  const workspace = useAgentsWorkspace({
    projectId: project.id,
    workspaceRoot: project.workspaceRoot,
  });
  const marketplace = useMarketplaceCatalog(project.environmentId);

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

  const filteredAgents = workspace.state.agents.filter((agent) => {
    const needle = query.trim().toLowerCase();
    if (needle.length === 0) return true;
    return (
      agent.name.toLowerCase().includes(needle) ||
      agent.role.toLowerCase().includes(needle) ||
      agent.status.includes(needle)
    );
  });

  const selectedAgents = workspace.state.agents.filter((agent) =>
    workspace.selectedIds.has(agent.id),
  );

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target;
      if (
        target instanceof HTMLElement &&
        (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable)
      ) {
        return;
      }
      if (event.key === "Delete" || event.key === "Backspace") {
        if (workspace.selectedIds.size > 0) {
          event.preventDefault();
          workspace.removeAgents([...workspace.selectedIds]);
        }
      }
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "a") {
        event.preventDefault();
        workspace.selectAll();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [workspace]);

  const openCreate = (parentId: string | null) => {
    setCreateParentId(parentId);
    setCreateOpen(true);
  };

  const addChild = () => {
    openCreate(workspace.activeAgentId);
  };

  const createTeam = () => {
    const parentId = workspace.activeAgentId;
    const base = workspace.state.agents.length;
    const roles = [
      ["Team Lead", "Coordinates the team and reports results."],
      ["Builder", "Implements the assigned slice."],
      ["Reviewer", "Verifies quality and signs off."],
    ] as const;
    const ids: string[] = [];
    roles.forEach(([role, specialization], index) => {
      const position = nodePosition(base + index);
      const agent = createAgent({
        name: role,
        role,
        specialization,
        parentId,
        providerInstanceId: providerOptions[0]?.id ?? "",
        providerLabel: providerOptions[0]?.label ?? msg("Default provider"),
        model: providerOptions[0]?.models[0] ?? "",
        tools: role === "Reviewer" ? ["run-tests", "browser"] : ["read-files", "edit-files"],
        x: position.x + 340,
        y: position.y,
        color: ROLE_COLORS[(base + index) % ROLE_COLORS.length] ?? "#5b8cff",
      });
      ids.push(agent.id);
      workspace.addAgent(agent);
    });
    workspace.groupAgents(ids, `${gt("Team")} ${workspace.state.groups.length + 1}`, "#5b8cff");
  };

  const createWorkflow = () => {
    const ordered = [...selectedAgents].sort((a, b) => a.x - b.x || a.y - b.y);
    for (let index = 1; index < ordered.length; index += 1) {
      workspace.addEdge(ordered[index - 1]!.id, ordered[index]!.id, "dependency", "success");
    }
  };

  const groupSelected = () => {
    if (selectedAgents.length === 0) return;
    workspace.groupAgents(
      selectedAgents.map((agent) => agent.id),
      `${gt("Team")} ${workspace.state.groups.length + 1}`,
      ROLE_COLORS[workspace.state.groups.length % ROLE_COLORS.length]!,
    );
  };

  const ungroupSelected = () => {
    selectedAgents.forEach((agent) => workspace.updateAgent(agent.id, { groupId: null }));
  };

  const toggleAllGroups = (collapsed: boolean) => {
    workspace.state.groups.forEach((group) => workspace.updateGroup(group.id, { collapsed }));
  };

  const runAgent = (id: string) => {
    workspace.setState((current) => startAgents(current, [id]));
  };

  const pauseAgent = (id: string) => {
    workspace.updateAgent(id, { status: "paused" });
  };

  const setInspectorTab = (tab: InspectorTab) => workspace.setInspectorTab(tab);

  const activeTasks = workspace.state.tasks.filter(
    (task) => task.agentId === workspace.activeAgentId,
  );

  return (
    <SidebarInset
      className="h-dvh min-h-0 overflow-hidden"
      style={
        {
          backgroundColor: "#070b16",
          color: "#dbe4f5",
          "--workspace-muted": "#8b98b8",
        } as CSSProperties
      }
    >
      <div className="flex h-full min-h-0 flex-col">
        <WorkspacePageHeader
          electron={isElectron}
          className="border-b bg-[#080d1a]"
          style={{ borderColor: "rgba(255,255,255,0.08)" }}
        >
          <div className="flex min-w-0 flex-1 items-center gap-2">
            <span className="grid size-7 shrink-0 place-items-center rounded-lg border border-white/10 bg-white/5">
              <UsersIcon className="size-4 text-[#8fb0ff]" />
            </span>
            <div className="min-w-0">
              <h1 className="truncate text-sm font-semibold text-white">
                <T>Agent Workspace</T>
              </h1>
              <p className="truncate text-3xs text-white/40">
                {project.title} · {workspace.stats.total} {gt("agents")} ·{" "}
                {workspace.stats.progress}% {gt("complete")}
              </p>
            </div>
          </div>
          <div className="flex shrink-0 items-center gap-1">
            <Select value={project.id} onValueChange={(value) => value && onProjectChange(value)}>
              <SelectTrigger size="sm" className="max-w-48">
                <SelectValue>{project.title}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {projects.map((candidate) => (
                  <SelectItem key={candidate.id} value={candidate.id}>
                    {candidate.title}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
            <Button size="sm" variant="outline" onClick={() => openCreate(null)}>
              <PlusIcon className="size-3.5" />
              {gt("Create agent")}
            </Button>
          </div>
        </WorkspacePageHeader>

        <div className="flex min-h-0 flex-1">
          <aside
            className="flex w-64 shrink-0 flex-col bg-[#080d1a]"
            style={{ borderRight: PANEL_BORDER }}
          >
            <div className="border-b border-white/8 p-2.5">
              <div className="grid grid-cols-4 gap-1.5">
                <Stat label={gt("Total")} value={workspace.stats.total} />
                <Stat
                  label={gt("Running")}
                  value={workspace.stats.running}
                  tone={AGENT_STATUS_TONES.running}
                />
                <Stat
                  label={gt("Blocked")}
                  value={workspace.stats.blocked}
                  tone={AGENT_STATUS_TONES.blocked}
                />
                <Stat
                  label={gt("Done")}
                  value={workspace.stats.completed}
                  tone={AGENT_STATUS_TONES.completed}
                />
              </div>
              <div className="mt-2 h-1 overflow-hidden rounded-full bg-white/10">
                <div
                  className="h-full rounded-full bg-[#5b8cff] transition-[width] duration-500"
                  style={{ width: `${workspace.stats.progress}%` }}
                />
              </div>
            </div>

            <div className="border-b border-white/8 p-2.5">
              <div className="relative">
                <SearchIcon className="pointer-events-none absolute left-2 top-1/2 size-3.5 -translate-y-1/2 text-white/35" />
                <Input
                  size="sm"
                  className="border-white/10 bg-white/5 pl-7 text-white placeholder:text-white/30"
                  placeholder={gt("Find an agent")}
                  value={query}
                  onValueChange={setQuery}
                />
              </div>
            </div>

            <div className="min-h-0 flex-1 overflow-y-auto py-1">
              {filteredAgents.map((agent) => (
                <button
                  key={agent.id}
                  type="button"
                  className={
                    workspace.activeAgentId === agent.id
                      ? "flex w-full items-center gap-2 border-l-2 border-[#5b8cff] bg-white/[0.07] px-2.5 py-1.5 text-left"
                      : "flex w-full items-center gap-2 border-l-2 border-transparent px-2.5 py-1.5 text-left hover:bg-white/[0.04]"
                  }
                  onClick={() => {
                    workspace.selectOnly(agent.id);
                    setInspectorTab("chat");
                  }}
                >
                  <span
                    className="grid size-6 shrink-0 place-items-center rounded-md text-4xs font-semibold text-white"
                    style={{ backgroundColor: `color-mix(in srgb, ${agent.color} 30%, #0b1120)` }}
                  >
                    {agent.name.slice(0, 2).toUpperCase()}
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-2xs font-medium text-white/85">
                      {agent.name}
                    </span>
                    <span className="block truncate text-4xs text-white/35">{agent.role}</span>
                  </span>
                  <span
                    className="size-1.5 shrink-0 rounded-full"
                    style={{ backgroundColor: AGENT_STATUS_TONES[agent.status] }}
                  />
                </button>
              ))}
            </div>

            <div className="border-t border-white/8 p-2">
              <p className="px-1 pb-1 text-4xs uppercase tracking-widest text-white/35">
                <T>Teams</T>
              </p>
              <div className="grid gap-0.5">
                {workspace.state.groups.length === 0 ? (
                  <p className="px-1 py-1 text-3xs text-white/30">
                    <T>No teams yet. Select agents and create a team.</T>
                  </p>
                ) : (
                  workspace.state.groups.map((group) => (
                    <div
                      key={group.id}
                      className="flex items-center gap-1 rounded px-1 py-0.5 text-3xs hover:bg-white/5"
                    >
                      <button
                        type="button"
                        className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                        onClick={() =>
                          workspace.updateGroup(group.id, { collapsed: !group.collapsed })
                        }
                      >
                        <span
                          className="size-1.5 rounded-full"
                          style={{ backgroundColor: group.color }}
                        />
                        <span className="truncate text-white/70">{group.name}</span>
                        <span className="text-white/30">
                          {
                            workspace.state.agents.filter((agent) => agent.groupId === group.id)
                              .length
                          }
                        </span>
                      </button>
                      <button
                        type="button"
                        aria-label={gt("Delete team {name}", { name: group.name })}
                        className="text-white/30 hover:text-red-300"
                        onClick={() => workspace.removeGroup(group.id)}
                      >
                        <Trash2Icon className="size-3" />
                      </button>
                    </div>
                  ))
                )}
              </div>
            </div>

            <div className="max-h-36 overflow-y-auto border-t border-white/8 p-2">
              <p className="px-1 pb-1 text-4xs uppercase tracking-widest text-white/35">
                <T>Activity</T>
              </p>
              {workspace.state.events
                .slice(-6)
                .reverse()
                .map((event) => (
                  <p key={event.id} className="px-1 py-0.5 text-4xs leading-snug text-white/45">
                    <span
                      className="mr-1 inline-block size-1 rounded-full align-middle"
                      style={{
                        backgroundColor:
                          event.tone === "error"
                            ? AGENT_STATUS_TONES.failed
                            : event.tone === "success"
                              ? AGENT_STATUS_TONES.completed
                              : "#5b8cff",
                      }}
                    />
                    {event.text}
                  </p>
                ))}
            </div>
          </aside>

          <main className="flex min-h-0 min-w-0 flex-1 flex-col">
            <div className="flex flex-wrap items-center gap-1 border-b border-white/8 bg-[#080d1a] px-2 py-1.5">
              <ToolButton disabled={!workspace.activeAgent} label={gt("Child")} onClick={addChild}>
                <BotIcon className="size-3.5" />
              </ToolButton>
              <ToolButton label={gt("Team")} onClick={createTeam}>
                <UsersIcon className="size-3.5" />
              </ToolButton>
              <ToolButton
                label={gt("Workflow")}
                disabled={selectedAgents.length < 2}
                onClick={createWorkflow}
              >
                <GitBranchIcon className="size-3.5" />
              </ToolButton>
              <ToolButton
                active={workspace.connectMode}
                label={gt("Connect")}
                onClick={() => workspace.setConnectMode(!workspace.connectMode)}
              >
                <Link2Icon className="size-3.5" />
              </ToolButton>
              <ToolButton
                active={workspace.showDependenciesOnly}
                label={gt("Dependencies")}
                onClick={() => workspace.setShowDependenciesOnly(!workspace.showDependenciesOnly)}
              >
                <WaypointsIcon className="size-3.5" />
              </ToolButton>
              <span className="mx-1 h-4 w-px bg-white/10" />
              <ToolButton
                label={gt("Run")}
                onClick={() => workspace.runSelected()}
                disabled={workspace.state.agents.length === 0}
              >
                <CirclePlayIcon className="size-3.5" />
              </ToolButton>
              <ToolButton label={gt("Pause all")} onClick={workspace.pause}>
                <CirclePauseIcon className="size-3.5" />
              </ToolButton>
              <ToolButton label={gt("Resume")} onClick={workspace.resume}>
                <RotateCcwIcon className="size-3.5" />
              </ToolButton>
              <span className="mx-1 h-4 w-px bg-white/10" />
              <ToolButton label={gt("Collapse all")} onClick={() => toggleAllGroups(true)}>
                <MinimizeIcon className="size-3.5" />
              </ToolButton>
              <ToolButton label={gt("Expand all")} onClick={() => toggleAllGroups(false)}>
                <ExpandIcon className="size-3.5" />
              </ToolButton>
              <ToolButton
                label={gt("Group")}
                disabled={selectedAgents.length === 0}
                onClick={groupSelected}
              >
                <LayoutGridIcon className="size-3.5" />
              </ToolButton>
              <ToolButton
                label={gt("Ungroup")}
                disabled={selectedAgents.length === 0}
                onClick={ungroupSelected}
              >
                <ShrinkIcon className="size-3.5" />
              </ToolButton>
              <span className="mx-1 h-4 w-px bg-white/10" />
              <ToolButton
                label={gt("Duplicate")}
                disabled={selectedAgents.length === 0}
                onClick={() => workspace.duplicateAgents([...workspace.selectedIds])}
              >
                <CopyIcon className="size-3.5" />
              </ToolButton>
              <ToolButton
                label={gt("Delete")}
                disabled={selectedAgents.length === 0}
                onClick={() => workspace.removeAgents([...workspace.selectedIds])}
              >
                <Trash2Icon className="size-3.5" />
              </ToolButton>
              <span className="ml-auto flex items-center gap-1">
                <ToolButton label={gt("Fit")} onClick={() => canvasRef.current?.fit()}>
                  <MaximizeIcon className="size-3.5" />
                </ToolButton>
                <ToolButton label={gt("Reset")} onClick={() => canvasRef.current?.reset()}>
                  <ListTodoIcon className="size-3.5" />
                </ToolButton>
                <ToolButton label={gt("Zoom out")} onClick={() => canvasRef.current?.zoomOut()}>
                  <ZoomOutIcon className="size-3.5" />
                </ToolButton>
                <span className="w-9 text-center text-3xs text-white/45">
                  {Math.round(workspace.state.viewport.zoom * 100)}%
                </span>
                <ToolButton label={gt("Zoom in")} onClick={() => canvasRef.current?.zoomIn()}>
                  <ZoomInIcon className="size-3.5" />
                </ToolButton>
              </span>
            </div>

            <AgentCanvas
              ref={canvasRef}
              state={workspace.state}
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
                workspace.selectOnly(id);
                setInspectorTab("chat");
              }}
              onPauseAgent={pauseAgent}
              onRunAgent={runAgent}
              onSelect={workspace.toggleSelected}
              onSetViewport={workspace.setViewport}
              onToggleGroup={(id) => {
                const group = workspace.state.groups.find((candidate) => candidate.id === id);
                if (group) workspace.updateGroup(id, { collapsed: !group.collapsed });
              }}
            />

            <div className="flex h-9 shrink-0 items-center gap-1 overflow-x-auto border-t border-white/8 bg-[#080d1a] px-2">
              <span className="shrink-0 text-4xs uppercase tracking-widest text-white/30">
                <T>Sessions</T>
              </span>
              {workspace.state.agents.slice(0, 12).map((agent) => (
                <button
                  key={agent.id}
                  type="button"
                  className={
                    workspace.activeAgentId === agent.id
                      ? "flex shrink-0 items-center gap-1.5 rounded border border-white/15 bg-white/10 px-1.5 py-0.5 text-3xs text-white"
                      : "flex shrink-0 items-center gap-1.5 rounded border border-transparent px-1.5 py-0.5 text-3xs text-white/55 hover:bg-white/5"
                  }
                  onClick={() => workspace.selectOnly(agent.id)}
                >
                  <span
                    className="size-1.5 rounded-full"
                    style={{ backgroundColor: AGENT_STATUS_TONES[agent.status] }}
                  />
                  {agent.name}
                  {agent.progress > 0 && agent.status !== "completed" ? (
                    <span className="text-4xs text-white/35">{agent.progress}%</span>
                  ) : null}
                </button>
              ))}
              <span className="ml-auto shrink-0 text-4xs text-white/30">
                {workspace.stats.activeTasks} {gt("active tasks")}
              </span>
            </div>
          </main>

          <AgentInspector
            agent={workspace.activeAgent}
            tab={workspace.inspectorTab}
            projectTitle={project.title}
            workspaceRoot={project.workspaceRoot}
            providerOptions={providerOptions}
            marketplaceItems={marketplace.items}
            messages={
              workspace.activeAgentId
                ? (workspace.state.messages[workspace.activeAgentId] ?? [])
                : []
            }
            tasks={activeTasks}
            onAddMessage={(text) => {
              if (workspace.activeAgentId === null) return;
              workspace.addMessage(workspace.activeAgentId, text, "user");
              workspace.addMessage(
                workspace.activeAgentId,
                "Instruction queued. The agent will apply it on its next step.",
                "system",
              );
            }}
            onAddChild={addChild}
            onDelete={() => {
              if (workspace.activeAgentId) workspace.removeAgents([workspace.activeAgentId]);
            }}
            onPause={() => {
              if (workspace.activeAgentId) pauseAgent(workspace.activeAgentId);
            }}
            onRun={() => {
              if (workspace.activeAgentId) runAgent(workspace.activeAgentId);
            }}
            onTabChange={setInspectorTab}
            onUpdate={(patch) => {
              if (workspace.activeAgentId) workspace.updateAgent(workspace.activeAgentId, patch);
            }}
          />
        </div>
      </div>

      {createOpen ? (
        <CreateAgentDialog
          agents={workspace.state.agents}
          defaultParentId={createParentId}
          marketplaceItems={marketplace.items}
          marketplaceLoading={marketplace.loading}
          providerOptions={providerOptions}
          onClose={() => setCreateOpen(false)}
          onCreate={(agent: WorkspaceAgent) => {
            workspace.addAgent(agent);
            setInspectorTab("chat");
          }}
        />
      ) : null}
    </SidebarInset>
  );
}
