/* oxlint-disable t3code/no-unreasoned-state-sync, shadcn/no-restyle -- The orchestration workspace has its own dark density and data-driven colors. */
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
  PanelLeftIcon,
  PanelRightIcon,
  PlusIcon,
  RotateCcwIcon,
  SearchIcon,
  ShrinkIcon,
  Trash2Icon,
  UnlinkIcon,
  XIcon,
  UsersIcon,
  WaypointsIcon,
  ZoomInIcon,
  ZoomOutIcon,
} from "lucide-react";
import { msg, T, useGT } from "gt-react";
import { useEffect, useRef, useState } from "react";

import { useNavigate } from "@tanstack/react-router";
import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Textarea } from "../ui/textarea";
import { AgentCanvas, type AgentCanvasHandle } from "./AgentCanvas";
import { startAgents, workspaceStats } from "./orchestration";
import { AGENT_STATUS_TONES, ROLE_COLORS } from "./types";
import { useAgentsWorkspaceContext } from "./AgentsWorkspaceContext";
import { visibleWorkspaceState } from "./teamDeletion";
import type { InspectorTab } from "./useAgentsWorkspace";
import { createAgent } from "./workspaceData";

/** Grid slot for new agents placed by the designer. */
function nodePosition(index: number): { x: number; y: number } {
  return { x: 80 + (index % 4) * 260, y: 80 + Math.floor(index / 4) * 180 };
}

const PANEL_BORDER = "1px solid var(--border)";

function Stat({ label, value, tone }: { label: string; value: number; tone?: string }) {
  return (
    <div className="rounded-lg border border-border bg-muted/50 px-2 py-1.5">
      <p className="text-4xs uppercase tracking-widest text-muted-foreground">{label}</p>
      <p className="text-sm font-semibold" style={{ color: tone ?? "var(--foreground)" }}>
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

/**
 * The original agent workspace designer (agent list, canvas toolbar, sessions bar, inspector),
 * shown inside the Design workflow mini window.
 */
export function LegacyWorkflowDesigner({
  onClose,
  onDeleteGroup,
}: {
  onClose: () => void;
  onDeleteGroup: (id: string, name: string) => void;
}) {
  const gt = useGT();
  const canvasRef = useRef<AgentCanvasHandle | null>(null);
  const [query, setQuery] = useState("");
  const [railOpen, setRailOpen] = useState(true);
  const [inspectorOpen, setInspectorOpen] = useState(true);
  const navigate = useNavigate();
  const { project, workspace, providerOptions } = useAgentsWorkspaceContext();
  const rawState = workspace.state;
  const visibleState = visibleWorkspaceState(rawState);
  const stats = workspaceStats(visibleState);

  const filteredAgents = visibleState.agents.filter((agent) => {
    const needle = query.trim().toLowerCase();
    if (needle.length === 0) return true;
    return (
      agent.name.toLowerCase().includes(needle) ||
      agent.role.toLowerCase().includes(needle) ||
      agent.status.includes(needle)
    );
  });

  const selectedAgents = visibleState.agents.filter((agent) => workspace.selectedIds.has(agent.id));

  // The designer edits the workflow, not the team: removing an agent here only drops its links.
  // Deleting a member stays an explicit action in its inspector or in Team Overview.
  const unlinkSelected = () => {
    const ids = new Set(workspace.selectedIds);
    if (ids.size === 0) return;
    workspace.setState((current) => ({
      ...current,
      edges: current.edges.filter((edge) => !ids.has(edge.source) && !ids.has(edge.target)),
      updatedAt: new Date().toISOString(),
    }));
  };

  // The saved viewport can leave most of a large team off screen; fit it on open instead.
  useEffect(() => {
    const frame = requestAnimationFrame(() => canvasRef.current?.fit());
    return () => cancelAnimationFrame(frame);
  }, []);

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
          unlinkSelected();
        }
      }
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "a") {
        event.preventDefault();
        workspace.selectAll();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [workspace, unlinkSelected]);

  // Creating an agent opens the app's create window; close the designer so it is visible.
  const openCreate = (parentId: string | null) => {
    onClose();
    navigate({
      href:
        parentId === null ? "/agents/new?type=agent" : `/agents/new?type=agent&parent=${parentId}`,
    });
  };

  const addChild = () => {
    openCreate(workspace.activeAgentId);
  };

  const createTeam = () => {
    const parentId = workspace.activeAgentId;
    const base = visibleState.agents.length;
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
      void workspace.addAgent(agent);
    });
    workspace.groupAgents(ids, `${gt("Team")} ${visibleState.groups.length + 1}`, "#5b8cff");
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
      `${gt("Team")} ${visibleState.groups.length + 1}`,
      ROLE_COLORS[visibleState.groups.length % ROLE_COLORS.length]!,
    );
  };

  const ungroupSelected = () => {
    selectedAgents.forEach((agent) => workspace.updateAgent(agent.id, { groupId: null }));
  };

  const toggleAllGroups = (collapsed: boolean) => {
    visibleState.groups.forEach((group) => workspace.updateGroup(group.id, { collapsed }));
  };

  const runAgent = (id: string) => {
    workspace.setState((current) => startAgents(current, [id]));
  };

  const pauseAgent = (id: string) => {
    workspace.updateAgent(id, { status: "paused" });
  };

  const setInspectorTab = (tab: InspectorTab) => workspace.setInspectorTab(tab);

  return (
    <div className="flex size-full min-h-0 flex-col overflow-hidden bg-background text-foreground">
      <div className="flex h-full min-h-0 flex-col">
        <div className="flex min-h-0 flex-1">
          <aside
            className={cn("flex w-64 shrink-0 flex-col bg-background", !railOpen && "hidden")}
            style={{ borderRight: PANEL_BORDER }}
          >
            <div className="border-b border-border p-2.5">
              <div className="mb-2.5 flex items-center gap-2">
                <span className="grid size-7 shrink-0 place-items-center rounded-lg border border-border bg-muted/60">
                  <UsersIcon className="size-4 text-primary" />
                </span>
                <div className="min-w-0">
                  <h1 className="truncate text-sm font-semibold text-foreground">
                    <T>Agent Workspace</T>
                  </h1>
                  <p className="truncate text-3xs text-muted-foreground">
                    {project.title} - {stats.total} {gt("agents")} - {stats.progress}%{" "}
                    {gt("complete")}
                  </p>
                </div>
              </div>
              <div className="grid grid-cols-4 gap-1.5">
                <Stat label={gt("Total")} value={stats.total} />
                <Stat
                  label={gt("Running")}
                  value={stats.running}
                  tone={AGENT_STATUS_TONES.running}
                />
                <Stat
                  label={gt("Blocked")}
                  value={stats.blocked}
                  tone={AGENT_STATUS_TONES.blocked}
                />
                <Stat
                  label={gt("Done")}
                  value={stats.completed}
                  tone={AGENT_STATUS_TONES.completed}
                />
              </div>
              <Button
                className="mt-2 w-full"
                size="sm"
                variant="outline"
                onClick={() => openCreate(null)}
              >
                <PlusIcon className="size-3.5" />
                {gt("Create agent")}
              </Button>
              <div className="mt-2 h-1 overflow-hidden rounded-full bg-muted">
                <div
                  className="h-full rounded-full bg-primary transition-[width] duration-500"
                  style={{ width: `${stats.progress}%` }}
                />
              </div>
            </div>

            <div className="border-b border-border p-2.5">
              <div className="relative">
                <SearchIcon className="pointer-events-none absolute left-2 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground" />
                <Input
                  size="sm"
                  className="border-border bg-muted/60 pl-7 text-foreground placeholder:text-muted-foreground"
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
                      ? "flex w-full items-center gap-2 border-l-2 border-primary bg-accent px-2.5 py-1.5 text-left"
                      : "flex w-full items-center gap-2 border-l-2 border-transparent px-2.5 py-1.5 text-left hover:bg-accent/50"
                  }
                  onClick={() => {
                    workspace.selectOnly(agent.id);
                    setInspectorTab("chat");
                  }}
                >
                  <span
                    className="grid size-6 shrink-0 place-items-center rounded-md text-4xs font-semibold text-foreground"
                    style={{
                      backgroundColor: `color-mix(in srgb, ${agent.color} 30%, var(--card))`,
                    }}
                  >
                    {agent.name.slice(0, 2).toUpperCase()}
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-2xs font-medium text-foreground">
                      {agent.name}
                    </span>
                    <span className="block truncate text-4xs text-muted-foreground">
                      {agent.role}
                    </span>
                  </span>
                  <span
                    className="size-1.5 shrink-0 rounded-full"
                    style={{ backgroundColor: AGENT_STATUS_TONES[agent.status] }}
                  />
                </button>
              ))}
            </div>

            <div className="border-t border-border p-2">
              <p className="px-1 pb-1 text-4xs uppercase tracking-widest text-muted-foreground">
                <T>Teams</T>
              </p>
              <div className="grid gap-0.5">
                {visibleState.groups.length === 0 ? (
                  <p className="px-1 py-1 text-3xs text-muted-foreground">
                    <T>No teams yet. Select agents and create a team.</T>
                  </p>
                ) : (
                  visibleState.groups.map((group) => (
                    <div
                      key={group.id}
                      className="flex items-center gap-1 rounded px-1 py-0.5 text-3xs hover:bg-muted/60"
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
                        <span className="truncate text-muted-foreground">{group.name}</span>
                        <span className="text-muted-foreground">
                          {visibleState.agents.filter((agent) => agent.groupId === group.id).length}
                        </span>
                      </button>
                      <button
                        type="button"
                        aria-label={gt("Delete team {name}", { name: group.name })}
                        className="text-muted-foreground hover:text-destructive"
                        onClick={() => onDeleteGroup(group.id, group.name)}
                      >
                        <Trash2Icon className="size-3" />
                      </button>
                    </div>
                  ))
                )}
              </div>
            </div>

            <div className="max-h-36 overflow-y-auto border-t border-border p-2">
              <p className="px-1 pb-1 text-4xs uppercase tracking-widest text-muted-foreground">
                <T>Activity</T>
              </p>
              {visibleState.events
                .slice(-6)
                .reverse()
                .map((event) => (
                  <p
                    key={event.id}
                    className="px-1 py-0.5 text-4xs leading-snug text-muted-foreground"
                  >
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
            <div className="flex flex-wrap items-center gap-1 border-b border-border bg-background px-2 py-1.5">
              <ToolButton
                active={railOpen}
                label={gt("Agents")}
                onClick={() => setRailOpen(!railOpen)}
              >
                <PanelLeftIcon className="size-3.5" />
              </ToolButton>
              <ToolButton
                active={inspectorOpen}
                disabled={!workspace.activeAgent}
                label={gt("Inspector")}
                onClick={() => setInspectorOpen(!inspectorOpen)}
              >
                <PanelRightIcon className="size-3.5" />
              </ToolButton>
              <span className="mx-1 h-4 w-px bg-muted" />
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
              <span className="mx-1 h-4 w-px bg-muted" />
              <ToolButton
                label={gt("Run")}
                onClick={() => workspace.runSelected()}
                disabled={visibleState.agents.length === 0}
              >
                <CirclePlayIcon className="size-3.5" />
              </ToolButton>
              <ToolButton label={gt("Pause all")} onClick={workspace.pause}>
                <CirclePauseIcon className="size-3.5" />
              </ToolButton>
              <ToolButton label={gt("Resume")} onClick={workspace.resume}>
                <RotateCcwIcon className="size-3.5" />
              </ToolButton>
              <span className="mx-1 h-4 w-px bg-muted" />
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
              <span className="mx-1 h-4 w-px bg-muted" />
              <ToolButton
                label={gt("Duplicate")}
                disabled={selectedAgents.length === 0}
                onClick={() => workspace.duplicateAgents([...workspace.selectedIds])}
              >
                <CopyIcon className="size-3.5" />
              </ToolButton>
              <ToolButton
                label={gt("Unlink")}
                disabled={selectedAgents.length === 0}
                onClick={unlinkSelected}
              >
                <UnlinkIcon className="size-3.5" />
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
                <span className="w-9 text-center text-3xs text-muted-foreground">
                  {Math.round(visibleState.viewport.zoom * 100)}%
                </span>
                <ToolButton label={gt("Zoom in")} onClick={() => canvasRef.current?.zoomIn()}>
                  <ZoomInIcon className="size-3.5" />
                </ToolButton>
              </span>
            </div>

            <AgentCanvas
              ref={canvasRef}
              state={visibleState}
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
                const group = visibleState.groups.find((candidate) => candidate.id === id);
                if (group) workspace.updateGroup(id, { collapsed: !group.collapsed });
              }}
            />

            <div className="flex h-9 shrink-0 items-center gap-1 overflow-x-auto border-t border-border bg-background px-2">
              <span className="shrink-0 text-4xs uppercase tracking-widest text-muted-foreground">
                <T>Sessions</T>
              </span>
              {visibleState.agents.slice(0, 12).map((agent) => (
                <button
                  key={agent.id}
                  type="button"
                  className={
                    workspace.activeAgentId === agent.id
                      ? "flex shrink-0 items-center gap-1.5 rounded border border-border bg-muted px-1.5 py-0.5 text-3xs text-foreground"
                      : "flex shrink-0 items-center gap-1.5 rounded border border-transparent px-1.5 py-0.5 text-3xs text-muted-foreground hover:bg-muted/60"
                  }
                  onClick={() => workspace.selectOnly(agent.id)}
                >
                  <span
                    className="size-1.5 rounded-full"
                    style={{ backgroundColor: AGENT_STATUS_TONES[agent.status] }}
                  />
                  {agent.name}
                  {agent.progress > 0 && agent.status !== "completed" ? (
                    <span className="text-4xs text-muted-foreground">{agent.progress}%</span>
                  ) : null}
                </button>
              ))}
              <span className="ml-auto shrink-0 text-4xs text-muted-foreground">
                {stats.activeTasks} {gt("active tasks")}
              </span>
            </div>
          </main>
          {workspace.activeAgent === null || !inspectorOpen ? null : (
            <AgentPromptPanel
              key={workspace.activeAgent.id}
              name={workspace.activeAgent.name}
              role={workspace.activeAgent.role}
              instructions={workspace.activeAgent.instructions}
              onChange={(patch) => {
                if (workspace.activeAgentId) {
                  workspace.updateAgent(workspace.activeAgentId, patch);
                }
              }}
              onClose={() => workspace.selectOnly(null)}
            />
          )}
        </div>
      </div>
    </div>
  );
}

/**
 * The selected agent's name, role and system prompt, editable right in the designer. The same
 * prompt is written to and read from Mermaid as "%% prompt Node: …" lines.
 */
function AgentPromptPanel({
  name,
  role,
  instructions,
  onChange,
  onClose,
}: {
  name: string;
  role: string;
  instructions: string;
  onChange: (patch: { name?: string; role?: string; instructions?: string }) => void;
  onClose: () => void;
}) {
  const gt = useGT();
  return (
    <aside className="flex w-72 shrink-0 flex-col gap-3 border-s border-border bg-background p-3">
      <div className="flex items-center justify-between gap-2">
        <p className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
          <T>Agent instructions</T>
        </p>
        <Button size="icon-xs" variant="ghost" aria-label={gt("Close")} onClick={onClose}>
          <XIcon className="size-3.5" />
        </Button>
      </div>
      <label className="grid gap-1">
        <span className="text-3xs text-muted-foreground">
          <T>Name</T>
        </span>
        <Input size="sm" value={name} onValueChange={(value) => onChange({ name: value })} />
      </label>
      <label className="grid gap-1">
        <span className="text-3xs text-muted-foreground">
          <T>Role</T>
        </span>
        <Input
          size="sm"
          value={role}
          placeholder={gt("No role yet")}
          onValueChange={(value) => onChange({ role: value })}
        />
      </label>
      <label className="grid min-h-0 flex-1 gap-1">
        <span className="text-3xs text-muted-foreground">
          <T>System prompt</T>
        </span>
        <Textarea
          className="min-h-40 flex-1"
          value={instructions}
          placeholder={gt(
            "What this agent owns, how it works, and what it hands back. The deputy can also write this for you.",
          )}
          onChange={(event) => onChange({ instructions: event.currentTarget.value })}
        />
      </label>
    </aside>
  );
}
