/* oxlint-disable t3code/no-unreasoned-state-sync, shadcn/no-restyle -- The orchestration workspace has its own dark density and data-driven colors. */
import {
  Link2Icon,
  MaximizeIcon,
  PanelRightCloseIcon,
  PanelRightOpenIcon,
  UnlinkIcon,
  WaypointsIcon,
  XIcon,
  ZoomInIcon,
  ZoomOutIcon,
} from "lucide-react";
import { T, useGT, useLocale, useMessages } from "gt-react";
import { useEffect, useRef, useState } from "react";

import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Textarea } from "../ui/textarea";
import { AgentCanvas, type AgentCanvasHandle } from "./AgentCanvas";
import { useAgentsWorkspaceContext } from "./AgentsWorkspaceContext";
import type { AgentsWorkspaceState } from "./types";
import { unlinkWorkflowSelection } from "./workflowDraft";
import { teamWorkflowLockReason } from "./workflowLock";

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
      aria-label={label}
      aria-pressed={active}
      disabled={disabled}
      size="xs"
      variant={active ? "secondary" : "ghost"}
      onClick={onClick}
    >
      {children}
      <span className="hidden lg:inline">{label}</span>
    </Button>
  );
}

/**
 * The workflow designer inside the Design workflow window: the canvas gets the room, with only
 * the tools used while drawing (connect, unlink, view) and the selected agent's prompt.
 */
export function LegacyWorkflowDesigner({ scope }: { scope: AgentsWorkspaceState }) {
  const gt = useGT();
  const messages = useMessages();
  const canvasRef = useRef<AgentCanvasHandle | null>(null);
  const [promptOpen, setPromptOpen] = useState(true);
  const { workspace, activeGroup, members, providerOptions } = useAgentsWorkspaceContext();
  // Only the open team's graph is shown and edited here; every other team stays out of reach.
  const visibleState = scope;
  const memberIds = new Set(visibleState.agents.map((agent) => agent.id));
  const hasSelection = visibleState.agents.some((agent) => workspace.selectedIds.has(agent.id));
  // The prompt panel may only edit a member of the open team.
  const activeAgent =
    workspace.activeAgent !== null && memberIds.has(workspace.activeAgent.id)
      ? workspace.activeAgent
      : null;
  const locale = useLocale();
  const lockReason =
    activeGroup === null
      ? null
      : teamWorkflowLockReason(
          members,
          visibleState.tasks.filter((task) => memberIds.has(task.agentId)),
          (visibleState.groupRequests ?? []).filter((request) => memberIds.has(request.agentId)),
          locale,
        );
  const locked = lockReason !== null;
  const lockText = lockReason === null ? null : messages(lockReason);

  // The designer edits the workflow, not the team: removing an agent here only drops the team's
  // links. Links to another team, and deleting members, stay explicit actions elsewhere.
  const unlinkSelected = () => {
    if (locked || activeGroup === null) return;
    workspace.setState((current) =>
      unlinkWorkflowSelection(current, activeGroup.id, workspace.selectedIds),
    );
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
        workspace.selectAll([...memberIds]);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [memberIds, workspace, unlinkSelected]);

  return (
    <div className="relative flex size-full min-h-0 overflow-hidden bg-background text-foreground">
      <main className="flex min-h-0 min-w-0 flex-1 flex-col">
        <div className="flex items-center gap-1 border-b border-border px-2 py-1">
          <ToolButton
            active={workspace.connectMode && !locked}
            disabled={locked}
            label={gt("Connect")}
            onClick={() => workspace.setConnectMode(!workspace.connectMode)}
          >
            <Link2Icon className="size-3.5" />
          </ToolButton>
          <ToolButton
            label={gt("Unlink")}
            disabled={locked || !hasSelection}
            onClick={unlinkSelected}
          >
            <UnlinkIcon className="size-3.5" />
          </ToolButton>
          <ToolButton
            active={workspace.showDependenciesOnly}
            label={gt("Dependencies")}
            onClick={() => workspace.setShowDependenciesOnly(!workspace.showDependenciesOnly)}
          >
            <WaypointsIcon className="size-3.5" />
          </ToolButton>
          {activeAgent === null ? null : (
            <ToolButton
              active={promptOpen}
              label={promptOpen ? gt("Hide agent panel") : gt("Show agent panel")}
              onClick={() => setPromptOpen(!promptOpen)}
            >
              {promptOpen ? (
                <PanelRightCloseIcon className="size-3.5" />
              ) : (
                <PanelRightOpenIcon className="size-3.5" />
              )}
            </ToolButton>
          )}
          <span className="ms-2 truncate text-3xs text-muted-foreground">
            {lockText ??
              (workspace.connectMode
                ? gt("Drag from one agent to another to link them.")
                : gt("Drag to move · click a link to remove it"))}
          </span>
          <span className="ms-auto flex items-center gap-0.5">
            <ToolButton label={gt("Fit")} onClick={() => canvasRef.current?.fit()}>
              <MaximizeIcon className="size-3.5" />
            </ToolButton>
            <ToolButton label={gt("Zoom out")} onClick={() => canvasRef.current?.zoomOut()}>
              <ZoomOutIcon className="size-3.5" />
            </ToolButton>
            <span className="w-9 text-center text-3xs tabular-nums text-muted-foreground">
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
          providerOptions={providerOptions}
          selectedIds={workspace.selectedIds}
          activeAgentId={activeAgent?.id ?? null}
          connectMode={locked ? false : workspace.connectMode}
          dependenciesOnly={workspace.showDependenciesOnly}
          onClearSelection={() => workspace.selectOnly(null)}
          onConnect={(source, target) => {
            if (locked) return;
            if (source.length > 0 && target.length > 0) {
              workspace.addEdge(source, target, "delegation");
            }
          }}
          onDeleteEdge={locked ? () => {} : workspace.removeEdge}
          onMoveAgent={(id, x, y) => workspace.updateAgent(id, { x, y })}
          onOpenAgent={(id) => {
            workspace.selectOnly(id);
            workspace.setInspectorTab("chat");
          }}
          onSelect={workspace.toggleSelected}
          onSetViewport={workspace.setViewport}
          onToggleGroup={(id) => {
            const group = visibleState.groups.find((candidate) => candidate.id === id);
            if (group) workspace.updateGroup(id, { collapsed: !group.collapsed });
          }}
        />
      </main>
      {activeAgent === null || !promptOpen ? null : (
        <AgentPromptPanel
          key={activeAgent.id}
          name={activeAgent.name}
          role={activeAgent.role}
          instructions={activeAgent.instructions}
          onChange={(patch) => workspace.updateAgent(activeAgent.id, patch)}
          onClose={() => workspace.selectOnly(null)}
        />
      )}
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
    <aside className="flex w-72 shrink-0 flex-col gap-3 border-s border-border bg-background p-3 max-sm:absolute max-sm:top-10 max-sm:bottom-0 max-sm:end-0 max-sm:z-10 max-sm:shadow-xl">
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
      <label className="flex min-h-0 flex-1 flex-col gap-1">
        <span className="text-3xs text-muted-foreground">
          <T>System prompt</T>
        </span>
        <Textarea
          className="min-h-40 flex-1 text-xs leading-relaxed"
          value={instructions}
          placeholder={gt(
            "What this agent owns, how it works, and what it hands back. The manager can also write this for you.",
          )}
          onChange={(event) => onChange({ instructions: event.currentTarget.value })}
        />
      </label>
    </aside>
  );
}
