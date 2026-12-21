/* oxlint-disable t3code/no-manual-memo, t3code/no-unreasoned-state-sync, react/set-state-in-effect, react/exhaustive-effect-dependencies, shadcn/no-raw-colors, shadcn/no-arbitrary-values -- The canvas syncs pointer, timer, and persistence APIs outside React and uses role colors. */
import {
  forwardRef,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
} from "react";
import {
  ChevronDownIcon,
  ChevronRightIcon,
  GaugeIcon,
  MessageSquareIcon,
  Settings2Icon,
  WaypointsIcon,
} from "lucide-react";
import { T, useGT, useMessages } from "gt-react";

import {
  AGENT_STATUS_LABELS,
  AGENT_STATUS_TONE,
  AGENT_STATUS_TONES,
  EDGE_COLORS,
  GROUP_PADDING,
  NODE_COLLAPSED_HEIGHT,
  NODE_HEIGHT,
  NODE_WIDTH,
  type AgentsWorkspaceState,
  type WorkspaceAgent,
  type WorkspaceEdge,
  type WorkspaceGroup,
  type WorkspaceViewport,
} from "./types";
import { STATUS_PALETTE, STATUS_PULSE_CLASS } from "~/lib/statusPalette";
import { cn } from "~/lib/utils";
import { isImageAvatar } from "./avatar";
import { agentHarnessLabel, modelLabelForSlug } from "./agentModelLabels";
import { backupModelBadge } from "./stoppedRecovery";
import type { ProviderOption } from "./agentForm";
import { edgeLanes, routeEdge, type Box } from "./workflowEdgeRoute";
import { viewportShowsAnyAgent } from "./viewportFit";

const MIN_ZOOM = 0.25;
const MAX_ZOOM = 2;
const VIEWPORT_PADDING = 64;

export interface AgentCanvasHandle {
  fit: () => void;
  reset: () => void;
  zoomIn: () => void;
  zoomOut: () => void;
}

interface AgentCanvasProps {
  state: AgentsWorkspaceState;
  selectedIds: ReadonlySet<string>;
  activeAgentId: string | null;
  connectMode: boolean;
  dependenciesOnly: boolean;
  onClearSelection: () => void;
  onConnect: (source: string, target: string) => void;
  onDeleteEdge: (id: string) => void;
  onMoveAgent: (id: string, x: number, y: number) => void;
  onOpenAgent: (id: string) => void;
  onSelect: (id: string, additive: boolean) => void;
  onSetViewport: (viewport: WorkspaceViewport) => void;
  onToggleGroup: (id: string) => void;
  providerOptions: ReadonlyArray<ProviderOption>;
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function nodeHeight(agent: WorkspaceAgent): number {
  return agent.collapsed ? NODE_COLLAPSED_HEIGHT : NODE_HEIGHT;
}

function groupBounds(
  group: WorkspaceGroup,
  agents: ReadonlyArray<WorkspaceAgent>,
): { x: number; y: number; width: number; height: number } | null {
  const members = agents.filter((agent) => agent.groupId === group.id);
  if (members.length === 0) return null;
  const minX = Math.min(...members.map((agent) => agent.x));
  const minY = Math.min(...members.map((agent) => agent.y));
  const maxX = Math.max(...members.map((agent) => agent.x + NODE_WIDTH));
  const maxY = Math.max(...members.map((agent) => agent.y + nodeHeight(agent)));
  return {
    x: minX - GROUP_PADDING,
    y: minY - GROUP_PADDING - 26,
    width: maxX - minX + GROUP_PADDING * 2,
    height: maxY - minY + GROUP_PADDING * 2 + 26,
  };
}

function agentBox(agent: WorkspaceAgent): Box {
  return { x: agent.x, y: agent.y, width: NODE_WIDTH, height: nodeHeight(agent) };
}

function StatusDot({ status }: { status: WorkspaceAgent["status"] }) {
  return (
    <span
      className={cn(
        "size-1.5 shrink-0 rounded-full",
        STATUS_PALETTE[AGENT_STATUS_TONE[status]].pulse && STATUS_PULSE_CLASS,
      )}
      style={{ backgroundColor: AGENT_STATUS_TONES[status] }}
    />
  );
}

function AgentCard({
  agent,
  active,
  selected,
  connectSource,
  onOpen,
  onPointerDown,
  onConnectStart,
  childCount,
  dependencies,
  modelLabel,
  backup,
}: {
  agent: WorkspaceAgent;
  active: boolean;
  selected: boolean;
  connectSource: boolean;
  childCount: number;
  dependencies: number;
  modelLabel: string;
  /** The backup model it runs on now, and its own model to return to after this request. */
  backup?: { readonly model: string; readonly original: string } | undefined;
  onOpen: () => void;
  onPointerDown: (event: ReactPointerEvent<HTMLElement>) => void;
  onConnectStart: (event: ReactPointerEvent<HTMLElement>) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  return (
    <article
      data-agent-node={agent.id}
      className={cn(
        "group/node absolute flex select-none flex-col overflow-hidden rounded-xl border bg-[var(--agent-card)] shadow-lg backdrop-blur-sm transition-shadow",
        selected && "ring-2 ring-[var(--agent-accent)]",
        active && !selected && "border-[var(--agent-accent)]",
        !selected && !active && "border-border hover:border-border",
      )}
      style={
        {
          left: agent.x,
          top: agent.y,
          width: NODE_WIDTH,
          height: nodeHeight(agent),
          "--agent-accent": agent.color,
          "--agent-card": "var(--card)",
        } as React.CSSProperties
      }
      onPointerDown={onPointerDown}
      onDoubleClick={onOpen}
    >
      <div
        className="h-0.5 w-full shrink-0"
        style={{ background: `linear-gradient(90deg, ${agent.color}, transparent)` }}
      />
      <div className="flex min-w-0 items-start gap-2 px-3 pt-2">
        <span
          className={cn(
            "mt-0.5 grid size-7 shrink-0 place-items-center overflow-hidden text-3xs font-semibold text-foreground",
            agent.avatar === undefined ? "rounded-lg" : "rounded-full",
          )}
          style={{ backgroundColor: `color-mix(in srgb, ${agent.color} 28%, var(--card))` }}
        >
          {agent.avatar === undefined ? (
            agent.name.slice(0, 2).toUpperCase()
          ) : isImageAvatar(agent.avatar) ? (
            <img src={agent.avatar} alt="" className="size-full object-cover" />
          ) : (
            <span className="text-base">{agent.avatar}</span>
          )}
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-1.5">
            <h3 className="min-w-0 truncate text-sm font-semibold text-foreground">{agent.name}</h3>
            {connectSource ? (
              <span className="rounded bg-muted px-1 text-4xs uppercase tracking-wider text-muted-foreground">
                <T>source</T>
              </span>
            ) : null}
          </div>
          <p className="truncate text-3xs uppercase tracking-widest text-muted-foreground">
            {agent.role}
          </p>
        </div>
        <span className="flex shrink-0 items-center gap-1 rounded-full border border-border bg-muted/60 px-1.5 py-0.5 text-4xs font-medium text-foreground/75">
          <StatusDot status={agent.status} />
          {messages(AGENT_STATUS_LABELS[agent.status])}
        </span>
      </div>

      {agent.collapsed ? null : (
        <div className="flex min-h-0 flex-1 flex-col px-3 pt-2">
          <p className="line-clamp-2 text-2xs leading-snug text-muted-foreground">
            {agent.specialization || agent.instructions || gt("No specialization yet.")}
          </p>
          <div className="mt-2 flex items-center gap-2 text-3xs text-muted-foreground">
            <span className="min-w-0 flex-1 truncate">{agent.currentTask}</span>
            <span className="shrink-0">{agent.progress}%</span>
          </div>
          <div className="mt-1 h-1 overflow-hidden rounded-full bg-muted">
            <div
              className="h-full rounded-full transition-[width] duration-500"
              style={{
                width: `${agent.progress}%`,
                backgroundColor:
                  agent.status === "failed" || agent.status === "blocked"
                    ? AGENT_STATUS_TONES.failed
                    : agent.status === "completed"
                      ? AGENT_STATUS_TONES.completed
                      : agent.color,
              }}
            />
          </div>
          <div className="mt-auto flex items-center justify-between gap-2 pb-1 pt-2 text-4xs text-muted-foreground">
            <span className="flex min-w-0 items-center gap-2">
              <span className="flex items-center gap-1">
                <WaypointsIcon className="size-3" />
                {childCount}
              </span>
              <span className="flex items-center gap-1">
                <GaugeIcon className="size-3" />
                {dependencies}
              </span>
              <span className="truncate">{modelLabel || agentHarnessLabel(agent)}</span>
              {backup === undefined ? null : (
                <span
                  aria-label={gt(
                    "Switched to a backup model ({backup}) after a stop; returns to {original} when this request finishes.",
                    { backup: backup.model, original: backup.original },
                  )}
                  className="shrink-0 rounded bg-warning/15 px-1 text-4xs font-medium uppercase tracking-wider text-warning"
                >
                  <T>Backup</T>
                </span>
              )}
            </span>
            <span className="flex shrink-0 items-center gap-0.5 opacity-0 transition-opacity group-hover/node:opacity-100 group-focus-within/node:opacity-100 pointer-coarse:opacity-100">
              <button
                type="button"
                data-no-drag
                aria-label={gt("Inspect {agent}", { agent: agent.name })}
                className="grid size-6 place-items-center rounded text-foreground/60 hover:bg-muted hover:text-foreground"
                onClick={(event) => {
                  event.stopPropagation();
                  onOpen();
                }}
              >
                <MessageSquareIcon className="size-3.5" />
              </button>
              <button
                type="button"
                data-no-drag
                aria-label={gt("Configure {agent}", { agent: agent.name })}
                className="grid size-6 place-items-center rounded text-foreground/60 hover:bg-muted hover:text-foreground"
                onClick={(event) => {
                  event.stopPropagation();
                  onOpen();
                }}
              >
                <Settings2Icon className="size-3.5" />
              </button>
            </span>
          </div>
        </div>
      )}

      <button
        type="button"
        data-no-drag
        data-connect-handle
        aria-label={gt("Connect from {agent}", { agent: agent.name })}
        className="absolute -right-2 top-1/2 grid size-5 -translate-y-1/2 place-items-center rounded-full border border-border bg-card text-muted-foreground opacity-0 transition-opacity hover:opacity-100 focus-visible:opacity-100 group-hover/node:opacity-100 pointer-coarse:opacity-100"
        onPointerDown={onConnectStart}
      >
        <span className="size-1.5 rounded-full" style={{ backgroundColor: agent.color }} />
      </button>
    </article>
  );
}

export const AgentCanvas = forwardRef<AgentCanvasHandle, AgentCanvasProps>(
  function AgentCanvas(props, ref) {
    const gt = useGT();
    /** What a link's label says: its condition and loop cap; a plain hand-off has none. */
    const edgeLabel = (edge: WorkspaceEdge): string | null => {
      const condition =
        edge.condition === "failure"
          ? gt("failure")
          : edge.condition === "success"
            ? gt("success")
            : edge.condition === "approval"
              ? gt("approval")
              : null;
      const cap = edge.maxLoops === undefined ? null : gt("max {count}", { count: edge.maxLoops });
      const parts = [condition, cap].filter((part): part is string => part !== null);
      return parts.length === 0 ? null : parts.join(" · ");
    };
    const containerRef = useRef<HTMLDivElement | null>(null);
    const [marquee, setMarquee] = useState<{
      startX: number;
      startY: number;
      x: number;
      y: number;
      additive: boolean;
    } | null>(null);
    const [wire, setWire] = useState<{
      source: string;
      startX: number;
      startY: number;
      x: number;
      y: number;
    } | null>(null);
    const [connectSource, setConnectSource] = useState<string | null>(null);
    const [spaceDown, setSpaceDown] = useState(false);
    const dragRef = useRef<{
      id: string;
      startClientX: number;
      startClientY: number;
      startX: number;
      startY: number;
      moved: boolean;
      /** A touch tap on an already selected node opens it: double-click is not a touch gesture. */
      openOnTap: boolean;
    } | null>(null);
    // Writing every pointer move to the workspace re-renders the whole page and persists it, which
    // made dragging lag and jump. Move a local preview instead and commit once on release.
    const [dragPreview, setDragPreview] = useState<{ id: string; x: number; y: number } | null>(
      null,
    );
    const [panPreview, setPanPreview] = useState<{ x: number; y: number } | null>(null);
    const [pinchPreview, setPinchPreview] = useState<{
      x: number;
      y: number;
      zoom: number;
    } | null>(null);
    const panRef = useRef<{
      x: number;
      y: number;
      startClientX: number;
      startClientY: number;
    } | null>(null);
    /** Live touch points, so two fingers pinch instead of panning or dragging a node. */
    const touchPointsRef = useRef(new Map<number, { x: number; y: number }>());
    const pinchRef = useRef<{
      startDistance: number;
      startZoom: number;
      anchorX: number;
      anchorY: number;
    } | null>(null);

    const view = useMemo(() => {
      const base = props.state;
      const agents =
        dragPreview === null
          ? base.agents
          : base.agents.map((agent) =>
              agent.id === dragPreview.id
                ? { ...agent, x: dragPreview.x, y: dragPreview.y }
                : agent,
            );
      const viewport =
        pinchPreview !== null
          ? { ...base.viewport, ...pinchPreview }
          : panPreview === null
            ? base.viewport
            : { ...base.viewport, x: panPreview.x, y: panPreview.y };
      return { ...base, agents, viewport };
    }, [dragPreview, panPreview, pinchPreview, props.state]);

    const collapsedGroups = useMemo(
      () => view.groups.filter((group) => group.collapsed).map((group) => group.id),
      [view.groups],
    );
    const hiddenAgents = useMemo(
      () =>
        new Set(
          view.agents
            .filter((agent) => agent.groupId !== null && collapsedGroups.includes(agent.groupId))
            .map((agent) => agent.id),
        ),
      [collapsedGroups, view.agents],
    );
    const visibleAgents = useMemo(
      () => view.agents.filter((agent) => !hiddenAgents.has(agent.id)),
      [hiddenAgents, view.agents],
    );
    const visibleEdges = useMemo(
      () =>
        view.edges.filter(
          (edge) => !hiddenAgents.has(edge.source) && !hiddenAgents.has(edge.target),
        ),
      [hiddenAgents, view.edges],
    );
    const lanes = useMemo(() => edgeLanes(visibleEdges), [visibleEdges]);
    const agentById = useMemo(
      () => new Map(view.agents.map((agent) => [agent.id, agent])),
      [view.agents],
    );

    const screenToWorld = (clientX: number, clientY: number) => {
      const rect = containerRef.current?.getBoundingClientRect();
      const viewport = view.viewport;
      if (!rect) return { x: 0, y: 0 };
      return {
        x: (clientX - rect.left - viewport.x) / viewport.zoom,
        y: (clientY - rect.top - viewport.y) / viewport.zoom,
      };
    };

    const fit = () => {
      const rect = containerRef.current?.getBoundingClientRect();
      if (!rect || visibleAgents.length === 0) return;
      const minX = Math.min(...visibleAgents.map((agent) => agent.x));
      const minY = Math.min(...visibleAgents.map((agent) => agent.y));
      const maxX = Math.max(...visibleAgents.map((agent) => agent.x + NODE_WIDTH));
      const maxY = Math.max(...visibleAgents.map((agent) => agent.y + nodeHeight(agent)));
      const contentWidth = maxX - minX + VIEWPORT_PADDING * 2;
      const contentHeight = maxY - minY + VIEWPORT_PADDING * 2;
      const zoom = clamp(
        Math.min(rect.width / contentWidth, rect.height / contentHeight),
        MIN_ZOOM,
        1,
      );
      props.onSetViewport({
        zoom,
        x: (rect.width - (maxX - minX) * zoom) / 2 - minX * zoom,
        y: (rect.height - (maxY - minY) * zoom) / 2 - minY * zoom,
      });
    };

    const fitIfOffscreen = () => {
      const rect = containerRef.current?.getBoundingClientRect();
      if (!rect || rect.width <= 0 || rect.height <= 0 || visibleAgents.length === 0) return;
      if (
        viewportShowsAnyAgent(
          view.viewport,
          { width: rect.width, height: rect.height },
          visibleAgents,
        )
      ) {
        return;
      }
      fit();
    };

    // The saved viewport is shared by the whole workspace, so opening a team whose cards sit
    // outside it would show an empty canvas. Fit once on open; a usable view is left untouched.
    const autoFittedRef = useRef(false);
    useEffect(() => {
      if (autoFittedRef.current || visibleAgents.length === 0) return;
      autoFittedRef.current = true;
      const frame = requestAnimationFrame(fitIfOffscreen);
      return () => cancelAnimationFrame(frame);
    }, [visibleAgents.length]);

    useImperativeHandle(ref, () => ({
      fit,
      reset: () => props.onSetViewport({ x: 20, y: 60, zoom: 0.85 }),
      zoomIn: () =>
        props.onSetViewport({
          ...view.viewport,
          zoom: clamp(view.viewport.zoom * 1.15, MIN_ZOOM, MAX_ZOOM),
        }),
      zoomOut: () =>
        props.onSetViewport({
          ...view.viewport,
          zoom: clamp(view.viewport.zoom / 1.15, MIN_ZOOM, MAX_ZOOM),
        }),
    }));

    useEffect(() => {
      const onKeyDown = (event: KeyboardEvent) => {
        if (event.code === "Space" && event.target instanceof HTMLElement) {
          const tag = event.target.tagName;
          if (tag === "INPUT" || tag === "TEXTAREA" || event.target.isContentEditable) return;
          setSpaceDown(true);
        }
      };
      const onKeyUp = (event: KeyboardEvent) => {
        if (event.code === "Space") setSpaceDown(false);
      };
      window.addEventListener("keydown", onKeyDown);
      window.addEventListener("keyup", onKeyUp);
      return () => {
        window.removeEventListener("keydown", onKeyDown);
        window.removeEventListener("keyup", onKeyUp);
      };
    }, []);

    useEffect(() => {
      if (!props.connectMode) setConnectSource(null);
    }, [props.connectMode]);

    const beginNodeDrag = (event: ReactPointerEvent<HTMLElement>, agent: WorkspaceAgent) => {
      if ((event.target as HTMLElement).closest("[data-no-drag]")) return;
      event.stopPropagation();
      if (props.connectMode) {
        if (connectSource === null) {
          setConnectSource(agent.id);
          props.onSelect(agent.id, true);
        } else if (connectSource !== agent.id) {
          props.onConnect(connectSource, agent.id);
          setConnectSource(null);
        }
        return;
      }
      props.onSelect(agent.id, event.shiftKey);
      if (!event.currentTarget.hasPointerCapture(event.pointerId)) {
        event.currentTarget.setPointerCapture(event.pointerId);
      }
      dragRef.current = {
        id: agent.id,
        startClientX: event.clientX,
        startClientY: event.clientY,
        startX: agent.x,
        startY: agent.y,
        moved: false,
        openOnTap: event.pointerType === "touch" && props.selectedIds.has(agent.id),
      };
    };

    const touchPair = () => {
      const points = [...touchPointsRef.current.values()];
      return points.length >= 2 ? { a: points[0]!, b: points[1]! } : null;
    };

    /** Two fingers: keep the world point under their midpoint and scale around it. */
    const startPinch = () => {
      const rect = containerRef.current?.getBoundingClientRect() ?? null;
      const pair = touchPair();
      if (rect === null || pair === null) return;
      const distance = Math.hypot(pair.b.x - pair.a.x, pair.b.y - pair.a.y);
      if (distance < 4) return;
      const midX = (pair.a.x + pair.b.x) / 2;
      const midY = (pair.a.y + pair.b.y) / 2;
      pinchRef.current = {
        startDistance: distance,
        startZoom: view.viewport.zoom,
        anchorX: (midX - rect.left - view.viewport.x) / view.viewport.zoom,
        anchorY: (midY - rect.top - view.viewport.y) / view.viewport.zoom,
      };
      // A second finger replaces whatever the first was dragging, panning or selecting.
      dragRef.current = null;
      panRef.current = null;
      setDragPreview(null);
      setPanPreview(null);
      setWire(null);
      setMarquee(null);
    };

    const updatePinch = () => {
      const pinch = pinchRef.current;
      const rect = containerRef.current?.getBoundingClientRect() ?? null;
      const pair = touchPair();
      if (pinch === null || rect === null || pair === null) return;
      const distance = Math.hypot(pair.b.x - pair.a.x, pair.b.y - pair.a.y);
      if (distance < 1) return;
      const zoom = clamp(pinch.startZoom * (distance / pinch.startDistance), MIN_ZOOM, MAX_ZOOM);
      const midX = (pair.a.x + pair.b.x) / 2;
      const midY = (pair.a.y + pair.b.y) / 2;
      setPinchPreview({
        zoom,
        x: midX - rect.left - pinch.anchorX * zoom,
        y: midY - rect.top - pinch.anchorY * zoom,
      });
    };

    useEffect(() => {
      const onMove = (event: PointerEvent) => {
        if (event.pointerType === "touch" && touchPointsRef.current.has(event.pointerId)) {
          touchPointsRef.current.set(event.pointerId, { x: event.clientX, y: event.clientY });
        }
        if (pinchRef.current !== null) {
          updatePinch();
          return;
        }
        if (dragRef.current) {
          const drag = dragRef.current;
          const dx = (event.clientX - drag.startClientX) / view.viewport.zoom;
          const dy = (event.clientY - drag.startClientY) / view.viewport.zoom;
          if (drag.moved || Math.abs(dx) > 2 || Math.abs(dy) > 2) {
            drag.moved = true;
            setDragPreview({ id: drag.id, x: drag.startX + dx, y: drag.startY + dy });
          }
          return;
        }
        if (panRef.current) {
          const pan = panRef.current;
          setPanPreview({
            x: pan.x + (event.clientX - pan.startClientX),
            y: pan.y + (event.clientY - pan.startClientY),
          });
          return;
        }
        if (wire) {
          const point = screenToWorld(event.clientX, event.clientY);
          setWire({ ...wire, x: point.x, y: point.y });
          return;
        }
        if (marquee) {
          const point = screenToWorld(event.clientX, event.clientY);
          setMarquee({ ...marquee, x: point.x, y: point.y });
        }
      };
      const onUp = (event: PointerEvent) => {
        if (event.pointerType === "touch") touchPointsRef.current.delete(event.pointerId);
        if (pinchRef.current !== null) {
          const preview = pinchPreview;
          pinchRef.current = null;
          if (preview !== null) props.onSetViewport(preview);
          setPinchPreview(null);
          return;
        }
        const drag = dragRef.current;
        if (drag !== null && dragPreview !== null) {
          props.onMoveAgent(dragPreview.id, Math.round(dragPreview.x), Math.round(dragPreview.y));
        }
        if (panRef.current !== null && panPreview !== null) {
          props.onSetViewport({ ...props.state.viewport, x: panPreview.x, y: panPreview.y });
        }
        dragRef.current = null;
        panRef.current = null;
        setDragPreview(null);
        setPanPreview(null);
        if (drag !== null && !drag.moved && drag.openOnTap) {
          props.onOpenAgent(drag.id);
          return;
        }
        if (wire) {
          const target = document
            .elementsFromPoint(event.clientX, event.clientY)
            .map((element) => element.closest("[data-agent-node]"))
            .find((element): element is HTMLElement => element instanceof HTMLElement);
          const targetId = target?.dataset.agentNode;
          if (targetId && targetId !== wire.source) props.onConnect(wire.source, targetId);
          setWire(null);
          return;
        }
        if (marquee) {
          const left = Math.min(marquee.startX, marquee.x);
          const right = Math.max(marquee.startX, marquee.x);
          const top = Math.min(marquee.startY, marquee.y);
          const bottom = Math.max(marquee.startY, marquee.y);
          const hits = visibleAgents.filter(
            (agent) =>
              agent.x < right &&
              agent.x + NODE_WIDTH > left &&
              agent.y < bottom &&
              agent.y + nodeHeight(agent) > top,
          );
          if (hits.length === 0) {
            if (!marquee.additive) props.onClearSelection();
          } else {
            hits.forEach((agent, index) => props.onSelect(agent.id, index > 0 || marquee.additive));
          }
          setMarquee(null);
        }
      };
      // The browser took the gesture (scroll, system back, a lost touch): drop every provisional
      // drag, pan, wire, marquee and pinch so a later pointerup cannot commit a stale move.
      const onCancel = (event: PointerEvent) => {
        if (event.pointerType === "touch") touchPointsRef.current.delete(event.pointerId);
        dragRef.current = null;
        panRef.current = null;
        pinchRef.current = null;
        setDragPreview(null);
        setPanPreview(null);
        setPinchPreview(null);
        setWire(null);
        setMarquee(null);
      };
      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
      window.addEventListener("pointercancel", onCancel);
      return () => {
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        window.removeEventListener("pointercancel", onCancel);
      };
    }, [
      agentById,
      dragPreview,
      marquee,
      panPreview,
      pinchPreview,
      props,
      view,
      visibleAgents,
      wire,
    ]);

    const onBackgroundPointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
      if ((event.target as HTMLElement).closest("[data-agent-node]")) return;
      if (event.pointerType === "touch") {
        // One finger on empty canvas pans; a tap still clears the selection.
        event.preventDefault();
        if (!event.currentTarget.hasPointerCapture(event.pointerId)) {
          event.currentTarget.setPointerCapture(event.pointerId);
        }
        panRef.current = {
          x: view.viewport.x,
          y: view.viewport.y,
          startClientX: event.clientX,
          startClientY: event.clientY,
        };
        if (!event.shiftKey) props.onClearSelection();
        return;
      }
      if (event.button === 1 || spaceDown) {
        event.preventDefault();
        if (!event.currentTarget.hasPointerCapture(event.pointerId)) {
          event.currentTarget.setPointerCapture(event.pointerId);
        }
        panRef.current = {
          x: view.viewport.x,
          y: view.viewport.y,
          startClientX: event.clientX,
          startClientY: event.clientY,
        };
        return;
      }
      if (event.button !== 0) return;
      if (!event.currentTarget.hasPointerCapture(event.pointerId)) {
        event.currentTarget.setPointerCapture(event.pointerId);
      }
      const start = screenToWorld(event.clientX, event.clientY);
      setMarquee({
        startX: start.x,
        startY: start.y,
        x: start.x,
        y: start.y,
        additive: event.shiftKey,
      });
      if (!event.shiftKey) props.onClearSelection();
    };

    // Capture phase, so a second finger still starts a pinch when it lands on a link or a node.
    const onCanvasPointerDownCapture = (event: ReactPointerEvent<HTMLDivElement>) => {
      if (event.pointerType !== "touch") return;
      touchPointsRef.current.set(event.pointerId, { x: event.clientX, y: event.clientY });
      if (touchPointsRef.current.size >= 2) {
        event.preventDefault();
        event.stopPropagation();
        startPinch();
        return;
      }
      if (!event.currentTarget.hasPointerCapture(event.pointerId)) {
        event.currentTarget.setPointerCapture(event.pointerId);
      }
    };

    useEffect(() => {
      const element = containerRef.current;
      if (element === null) return;
      const onWheel = (event: WheelEvent) => {
        event.preventDefault();
        const rect = element.getBoundingClientRect();
        const viewport = view.viewport;
        const factor = event.deltaY < 0 ? 1.08 : 1 / 1.08;
        const zoom = clamp(viewport.zoom * factor, MIN_ZOOM, MAX_ZOOM);
        const pointerX = event.clientX - rect.left;
        const pointerY = event.clientY - rect.top;
        props.onSetViewport({
          zoom,
          x: pointerX - ((pointerX - viewport.x) * zoom) / viewport.zoom,
          y: pointerY - ((pointerY - viewport.y) * zoom) / viewport.zoom,
        });
      };
      element.addEventListener("wheel", onWheel, { passive: false });
      return () => element.removeEventListener("wheel", onWheel);
    }, [props.onSetViewport, view.viewport]);

    const groupRects = view.groups
      .map((group) => ({ group, bounds: groupBounds(group, view.agents) }))
      .filter(
        (
          entry,
        ): entry is {
          group: WorkspaceGroup;
          bounds: NonNullable<ReturnType<typeof groupBounds>>;
        } => entry.bounds !== null,
      );

    return (
      <div
        ref={containerRef}
        className="relative min-h-0 flex-1 touch-none overflow-hidden bg-background"
        onPointerDownCapture={onCanvasPointerDownCapture}
        onPointerDown={onBackgroundPointerDown}
      >
        <div
          className="absolute left-0 top-0"
          style={{
            transform: `translate(${view.viewport.x}px, ${view.viewport.y}px) scale(${view.viewport.zoom})`,
            transformOrigin: "0 0",
          }}
        >
          <svg
            className="pointer-events-none absolute left-0 top-0 overflow-visible"
            width={1}
            height={1}
            aria-hidden
          >
            {groupRects.map(({ group, bounds }) => (
              <g key={group.id}>
                <rect
                  x={bounds.x}
                  y={bounds.y}
                  width={bounds.width}
                  height={bounds.height}
                  rx={18}
                  fill={`color-mix(in srgb, ${group.color} 7%, transparent)`}
                  stroke={`color-mix(in srgb, ${group.color} 34%, transparent)`}
                  strokeDasharray="6 8"
                />
              </g>
            ))}
            {visibleEdges.map((edge) => {
              const source = agentById.get(edge.source);
              const target = agentById.get(edge.target);
              if (!source || !target) return null;
              const dimmed =
                props.dependenciesOnly && edge.kind !== "dependency" && edge.kind !== "result";
              const route = routeEdge(agentBox(source), agentBox(target), lanes.get(edge.id));
              const path = route.path;
              const label = edgeLabel(edge);
              return (
                <g
                  key={edge.id}
                  role="button"
                  tabIndex={0}
                  aria-label={gt("Remove link from {source} to {target}", {
                    source: source.name,
                    target: target.name,
                  })}
                  className="pointer-events-auto cursor-pointer outline-none"
                  opacity={dimmed ? 0.18 : 0.95}
                  onClick={(event) => {
                    event.stopPropagation();
                    props.onDeleteEdge(edge.id);
                  }}
                  onKeyDown={(event) => {
                    if (event.key !== "Enter" && event.key !== " ") return;
                    event.preventDefault();
                    props.onDeleteEdge(edge.id);
                  }}
                  onPointerDown={(event) => event.stopPropagation()}
                >
                  {/* A wide transparent stroke makes a thin link easy to hit; the visible path does not catch pointers. */}
                  <path
                    d={path}
                    fill="none"
                    stroke="transparent"
                    strokeWidth={18}
                    pointerEvents="stroke"
                  />
                  <path
                    d={path}
                    fill="none"
                    stroke={EDGE_COLORS[edge.kind]}
                    strokeWidth={1.75}
                    strokeLinejoin="round"
                    strokeDasharray={
                      edge.kind === "communication"
                        ? "5 6"
                        : edge.kind === "dependency"
                          ? "2 5"
                          : undefined
                    }
                    markerEnd={`url(#arrow-${edge.kind})`}
                    pointerEvents="none"
                  />
                  {label === null ? null : (
                    // A label sits on the middle of the link, like a draw.io edge label.
                    <g pointerEvents="none">
                      <rect
                        x={route.label.x - (label.length * 5.6 + 12) / 2}
                        y={route.label.y - 9}
                        width={label.length * 5.6 + 12}
                        height={18}
                        rx={9}
                        fill="var(--background)"
                        stroke={EDGE_COLORS[edge.kind]}
                        strokeWidth={1}
                      />
                      <text
                        x={route.label.x}
                        y={route.label.y}
                        dominantBaseline="central"
                        textAnchor="middle"
                        fontSize={10}
                        fontWeight={500}
                        fill={EDGE_COLORS[edge.kind]}
                      >
                        {label}
                      </text>
                    </g>
                  )}
                </g>
              );
            })}
            <defs>
              {(Object.keys(EDGE_COLORS) as Array<WorkspaceEdge["kind"]>).map((kind) => (
                <marker
                  key={kind}
                  id={`arrow-${kind}`}
                  viewBox="0 0 10 10"
                  refX="10"
                  refY="5"
                  markerWidth="9"
                  markerHeight="9"
                  markerUnits="userSpaceOnUse"
                  orient="auto"
                >
                  <path d="M 0 0 L 10 5 L 0 10 z" fill={EDGE_COLORS[kind]} />
                </marker>
              ))}
            </defs>
            {wire ? (
              <path
                d={`M ${wire.startX} ${wire.startY} C ${wire.startX + 80} ${wire.startY}, ${wire.x - 80} ${wire.y}, ${wire.x} ${wire.y}`}
                fill="none"
                stroke="var(--primary)"
                strokeWidth={2}
                strokeDasharray="6 5"
              />
            ) : null}
            {marquee ? (
              <rect
                x={Math.min(marquee.startX, marquee.x)}
                y={Math.min(marquee.startY, marquee.y)}
                width={Math.abs(marquee.x - marquee.startX)}
                height={Math.abs(marquee.y - marquee.startY)}
                fill="color-mix(in srgb, var(--primary) 14%, transparent)"
                stroke="var(--primary)"
                strokeWidth={1}
                rx={6}
              />
            ) : null}
          </svg>

          {groupRects.map(({ group, bounds }) => {
            const members = view.agents.filter((agent) => agent.groupId === group.id);
            return (
              <div
                key={group.id}
                className="absolute flex items-center gap-2"
                style={{ left: bounds.x + 14, top: bounds.y + 6 }}
              >
                <button
                  type="button"
                  className="pointer-events-auto flex items-center gap-1.5 rounded-full border border-border bg-muted/60 px-2 py-0.5 text-3xs font-medium text-foreground/75 backdrop-blur"
                  style={{ color: group.color }}
                  onClick={() => props.onToggleGroup(group.id)}
                >
                  {group.collapsed ? (
                    <ChevronRightIcon className="size-3" />
                  ) : (
                    <ChevronDownIcon className="size-3" />
                  )}
                  {group.name}
                  <span className="text-muted-foreground">{members.length}</span>
                </button>
              </div>
            );
          })}

          {view.groups
            .filter((group) => group.collapsed)
            .map((group) => {
              const bounds = groupBounds(group, view.agents);
              if (!bounds) return null;
              const members = view.agents.filter((agent) => agent.groupId === group.id);
              return (
                <button
                  key={`collapsed-${group.id}`}
                  type="button"
                  className="absolute flex h-16 w-64 flex-col items-start justify-center rounded-xl border border-border bg-card px-4 text-left shadow-xl"
                  style={{ left: bounds.x, top: bounds.y + 22 }}
                  onClick={() => props.onToggleGroup(group.id)}
                >
                  <span className="text-2xs font-semibold" style={{ color: group.color }}>
                    {group.name}
                  </span>
                  <span className="text-3xs text-muted-foreground">
                    {members.length} {gt("agents")} · {gt("collapsed")}
                  </span>
                </button>
              );
            })}

          {visibleAgents.map((agent) => (
            <AgentCard
              key={agent.id}
              active={props.activeAgentId === agent.id}
              agent={agent}
              childCount={view.agents.filter((candidate) => candidate.parentId === agent.id).length}
              dependencies={
                view.edges.filter((edge) => edge.target === agent.id && edge.kind === "dependency")
                  .length
              }
              selected={props.selectedIds.has(agent.id)}
              modelLabel={modelLabelForSlug(
                props.providerOptions,
                agent.providerInstanceId,
                agent.model,
              )}
              backup={backupModelBadge(view, agent.id)}
              connectSource={connectSource === agent.id}
              onConnectStart={(event) => {
                event.stopPropagation();
                const point = screenToWorld(event.clientX, event.clientY);
                setWire({
                  source: agent.id,
                  startX: agent.x + NODE_WIDTH,
                  startY: agent.y + nodeHeight(agent) / 2,
                  x: point.x,
                  y: point.y,
                });
              }}
              onOpen={() => {
                props.onSelect(agent.id, false);
                props.onOpenAgent(agent.id);
              }}
              onPointerDown={(event) => beginNodeDrag(event, agent)}
            />
          ))}
        </div>

        {visibleAgents.length === 0 ? (
          <div className="pointer-events-none absolute inset-0 grid place-items-center">
            <div className="max-w-sm rounded-2xl border border-border bg-card px-6 py-5 text-center">
              <p className="text-sm font-medium text-foreground">
                <T>Your agent canvas is empty</T>
              </p>
              <p className="mt-1 text-xs text-muted-foreground">
                <T>Create an agent or start from a template to build your team.</T>
              </p>
            </div>
          </div>
        ) : null}

        <div className="pointer-events-none absolute bottom-3 left-3 rounded-md border border-border bg-muted/60 px-2 py-1 text-3xs text-muted-foreground backdrop-blur">
          {gt("Drag to select · Space or middle-drag to pan · Wheel or pinch to zoom")}
        </div>
      </div>
    );
  },
);
