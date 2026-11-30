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
  CirclePauseIcon,
  CirclePlayIcon,
  GaugeIcon,
  MessageSquareIcon,
  Settings2Icon,
  WaypointsIcon,
} from "lucide-react";
import { T, useGT } from "gt-react";

import {
  AGENT_STATUS_LABELS,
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
import { cn } from "~/lib/utils";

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
  onPauseAgent: (id: string) => void;
  onRunAgent: (id: string) => void;
  onSelect: (id: string, additive: boolean) => void;
  onSetViewport: (viewport: WorkspaceViewport) => void;
  onToggleGroup: (id: string) => void;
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

function edgePath(source: WorkspaceAgent, target: WorkspaceAgent): string {
  const sx = source.x + NODE_WIDTH;
  const sy = source.y + nodeHeight(source) / 2;
  const tx = target.x;
  const ty = target.y + nodeHeight(target) / 2;
  const dx = Math.max(60, Math.abs(tx - sx) * 0.5);
  return `M ${sx} ${sy} C ${sx + dx} ${sy}, ${tx - dx} ${ty}, ${tx} ${ty}`;
}

function StatusDot({ status }: { status: WorkspaceAgent["status"] }) {
  return (
    <span
      className="size-1.5 shrink-0 rounded-full"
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
  onQuickRun,
  onQuickPause,
  childCount,
  dependencies,
}: {
  agent: WorkspaceAgent;
  active: boolean;
  selected: boolean;
  connectSource: boolean;
  childCount: number;
  dependencies: number;
  onOpen: () => void;
  onPointerDown: (event: ReactPointerEvent<HTMLElement>) => void;
  onConnectStart: (event: ReactPointerEvent<HTMLElement>) => void;
  onQuickRun: () => void;
  onQuickPause: () => void;
}) {
  const gt = useGT();
  return (
    <article
      data-agent-node={agent.id}
      className={cn(
        "group/node absolute flex select-none flex-col overflow-hidden rounded-xl border bg-[var(--agent-card)] shadow-[0_18px_40px_-24px_rgba(0,0,0,0.9)] backdrop-blur-sm transition-shadow",
        selected && "ring-2 ring-[var(--agent-accent)]",
        active && !selected && "border-[var(--agent-accent)]",
        !selected && !active && "border-white/10 hover:border-white/25",
      )}
      style={
        {
          left: agent.x,
          top: agent.y,
          width: NODE_WIDTH,
          height: nodeHeight(agent),
          "--agent-accent": agent.color,
          "--agent-card": "color-mix(in srgb, #0d1424 88%, transparent)",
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
          className="mt-0.5 grid size-7 shrink-0 place-items-center rounded-lg text-3xs font-semibold text-white"
          style={{ backgroundColor: `color-mix(in srgb, ${agent.color} 28%, #0b1120)` }}
        >
          {agent.name.slice(0, 2).toUpperCase()}
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-1.5">
            <h3 className="min-w-0 truncate text-[13px] font-semibold text-white">{agent.name}</h3>
            {connectSource ? (
              <span className="rounded bg-white/10 px-1 text-4xs uppercase tracking-wider text-white/70">
                <T>source</T>
              </span>
            ) : null}
          </div>
          <p className="truncate text-3xs uppercase tracking-widest text-white/45">{agent.role}</p>
        </div>
        <span className="flex shrink-0 items-center gap-1 rounded-full border border-white/10 bg-black/20 px-1.5 py-0.5 text-4xs font-medium text-white/75">
          <StatusDot status={agent.status} />
          {AGENT_STATUS_LABELS[agent.status]}
        </span>
      </div>

      {agent.collapsed ? null : (
        <div className="flex min-h-0 flex-1 flex-col px-3 pt-2">
          <p className="line-clamp-2 text-2xs leading-snug text-white/62">
            {agent.specialization || agent.instructions || gt("No specialization yet.")}
          </p>
          <div className="mt-2 flex items-center gap-2 text-3xs text-white/45">
            <span className="min-w-0 flex-1 truncate">{agent.currentTask}</span>
            <span className="shrink-0">{agent.progress}%</span>
          </div>
          <div className="mt-1 h-1 overflow-hidden rounded-full bg-white/10">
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
          <div className="mt-auto flex items-center justify-between gap-2 pb-1 pt-2 text-4xs text-white/40">
            <span className="flex min-w-0 items-center gap-2">
              <span className="flex items-center gap-1">
                <WaypointsIcon className="size-3" />
                {childCount}
              </span>
              <span className="flex items-center gap-1">
                <GaugeIcon className="size-3" />
                {dependencies}
              </span>
              <span className="truncate">{agent.model || agent.harness}</span>
            </span>
            <span className="flex shrink-0 items-center gap-0.5 opacity-0 transition-opacity group-hover/node:opacity-100">
              <button
                type="button"
                data-no-drag
                aria-label={gt("Run {agent}", { agent: agent.name })}
                className="grid size-6 place-items-center rounded text-white/60 hover:bg-white/10 hover:text-white"
                onClick={(event) => {
                  event.stopPropagation();
                  onQuickRun();
                }}
              >
                <CirclePlayIcon className="size-3.5" />
              </button>
              <button
                type="button"
                data-no-drag
                aria-label={gt("Pause {agent}", { agent: agent.name })}
                className="grid size-6 place-items-center rounded text-white/60 hover:bg-white/10 hover:text-white"
                onClick={(event) => {
                  event.stopPropagation();
                  onQuickPause();
                }}
              >
                <CirclePauseIcon className="size-3.5" />
              </button>
              <button
                type="button"
                data-no-drag
                aria-label={gt("Inspect {agent}", { agent: agent.name })}
                className="grid size-6 place-items-center rounded text-white/60 hover:bg-white/10 hover:text-white"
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
                className="grid size-6 place-items-center rounded text-white/60 hover:bg-white/10 hover:text-white"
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
        className="absolute -right-2 top-1/2 grid size-5 -translate-y-1/2 place-items-center rounded-full border border-white/25 bg-[#0b1120] text-white/70 opacity-0 transition-opacity hover:opacity-100 group-hover/node:opacity-100"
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
      offsetX: number;
      offsetY: number;
      moved: boolean;
    } | null>(null);
    const panRef = useRef<{
      x: number;
      y: number;
      startClientX: number;
      startClientY: number;
    } | null>(null);

    const collapsedGroups = useMemo(
      () => props.state.groups.filter((group) => group.collapsed).map((group) => group.id),
      [props.state.groups],
    );
    const hiddenAgents = useMemo(
      () =>
        new Set(
          props.state.agents
            .filter((agent) => agent.groupId !== null && collapsedGroups.includes(agent.groupId))
            .map((agent) => agent.id),
        ),
      [collapsedGroups, props.state.agents],
    );
    const visibleAgents = useMemo(
      () => props.state.agents.filter((agent) => !hiddenAgents.has(agent.id)),
      [hiddenAgents, props.state.agents],
    );
    const visibleEdges = useMemo(
      () =>
        props.state.edges.filter(
          (edge) => !hiddenAgents.has(edge.source) && !hiddenAgents.has(edge.target),
        ),
      [hiddenAgents, props.state.edges],
    );
    const agentById = useMemo(
      () => new Map(props.state.agents.map((agent) => [agent.id, agent])),
      [props.state.agents],
    );

    const screenToWorld = (clientX: number, clientY: number) => {
      const rect = containerRef.current?.getBoundingClientRect();
      const viewport = props.state.viewport;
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

    useImperativeHandle(ref, () => ({
      fit,
      reset: () => props.onSetViewport({ x: 20, y: 60, zoom: 0.85 }),
      zoomIn: () =>
        props.onSetViewport({
          ...props.state.viewport,
          zoom: clamp(props.state.viewport.zoom * 1.15, MIN_ZOOM, MAX_ZOOM),
        }),
      zoomOut: () =>
        props.onSetViewport({
          ...props.state.viewport,
          zoom: clamp(props.state.viewport.zoom / 1.15, MIN_ZOOM, MAX_ZOOM),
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
      dragRef.current = {
        id: agent.id,
        offsetX: event.clientX,
        offsetY: event.clientY,
        moved: false,
      };
    };

    useEffect(() => {
      const onMove = (event: PointerEvent) => {
        if (dragRef.current) {
          const drag = dragRef.current;
          const dx = (event.clientX - drag.offsetX) / props.state.viewport.zoom;
          const dy = (event.clientY - drag.offsetY) / props.state.viewport.zoom;
          if (Math.abs(dx) > 1 || Math.abs(dy) > 1) {
            drag.moved = true;
            drag.offsetX = event.clientX;
            drag.offsetY = event.clientY;
            const agent = agentById.get(drag.id);
            if (agent) props.onMoveAgent(drag.id, agent.x + dx, agent.y + dy);
          }
          return;
        }
        if (panRef.current) {
          const pan = panRef.current;
          props.onSetViewport({
            ...props.state.viewport,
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
        dragRef.current = null;
        panRef.current = null;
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
      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
      return () => {
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
      };
    }, [agentById, marquee, props, visibleAgents, wire]);

    const onBackgroundPointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
      if ((event.target as HTMLElement).closest("[data-agent-node]")) return;
      if (event.button === 1 || spaceDown) {
        event.preventDefault();
        panRef.current = {
          x: props.state.viewport.x,
          y: props.state.viewport.y,
          startClientX: event.clientX,
          startClientY: event.clientY,
        };
        return;
      }
      if (event.button !== 0) return;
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

    useEffect(() => {
      const element = containerRef.current;
      if (element === null) return;
      const onWheel = (event: WheelEvent) => {
        event.preventDefault();
        const rect = element.getBoundingClientRect();
        const viewport = props.state.viewport;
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
    }, [props.onSetViewport, props.state.viewport]);

    const groupRects = props.state.groups
      .map((group) => ({ group, bounds: groupBounds(group, props.state.agents) }))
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
        className="relative min-h-0 flex-1 overflow-hidden"
        onPointerDown={onBackgroundPointerDown}
        style={{
          backgroundColor: "#070b16",
          backgroundImage:
            "radial-gradient(circle at 20% 0%, rgba(50, 88, 180, 0.24), transparent 55%), radial-gradient(circle at 90% 90%, rgba(28, 74, 96, 0.2), transparent 50%), radial-gradient(rgba(255,255,255,0.09) 1px, transparent 1px)",
          backgroundSize: "auto, auto, 26px 26px",
        }}
      >
        <div
          className="absolute left-0 top-0"
          style={{
            transform: `translate(${props.state.viewport.x}px, ${props.state.viewport.y}px) scale(${props.state.viewport.zoom})`,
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
              const isResult = edge.kind === "result";
              return (
                <g key={edge.id} className="pointer-events-auto" opacity={dimmed ? 0.18 : 0.95}>
                  <path
                    d={edgePath(source, target)}
                    fill="none"
                    stroke={EDGE_COLORS[edge.kind]}
                    strokeWidth={edge.kind === "dependency" ? 2 : 1.6}
                    strokeDasharray={edge.kind === "communication" ? "5 6" : undefined}
                    markerEnd={`url(#arrow-${edge.kind})`}
                  />
                  {isResult ? null : null}
                </g>
              );
            })}
            <defs>
              {(Object.keys(EDGE_COLORS) as Array<WorkspaceEdge["kind"]>).map((kind) => (
                <marker
                  key={kind}
                  id={`arrow-${kind}`}
                  viewBox="0 0 10 10"
                  refX="8"
                  refY="5"
                  markerWidth="7"
                  markerHeight="7"
                  orient="auto-start-reverse"
                >
                  <path d="M 0 0 L 10 5 L 0 10 z" fill={EDGE_COLORS[kind]} />
                </marker>
              ))}
            </defs>
            {wire ? (
              <path
                d={`M ${wire.startX} ${wire.startY} C ${wire.startX + 80} ${wire.startY}, ${wire.x - 80} ${wire.y}, ${wire.x} ${wire.y}`}
                fill="none"
                stroke="#9db7ff"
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
                fill="rgba(91,140,255,0.12)"
                stroke="rgba(140,175,255,0.75)"
                strokeWidth={1}
                rx={6}
              />
            ) : null}
          </svg>

          {groupRects.map(({ group, bounds }) => {
            const members = props.state.agents.filter((agent) => agent.groupId === group.id);
            return (
              <div
                key={group.id}
                className="absolute flex items-center gap-2"
                style={{ left: bounds.x + 14, top: bounds.y + 6 }}
              >
                <button
                  type="button"
                  className="pointer-events-auto flex items-center gap-1.5 rounded-full border border-white/10 bg-black/30 px-2 py-0.5 text-3xs font-medium text-white/75 backdrop-blur"
                  style={{ color: group.color }}
                  onClick={() => props.onToggleGroup(group.id)}
                >
                  {group.collapsed ? (
                    <ChevronRightIcon className="size-3" />
                  ) : (
                    <ChevronDownIcon className="size-3" />
                  )}
                  {group.name}
                  <span className="text-white/40">{members.length}</span>
                </button>
              </div>
            );
          })}

          {props.state.groups
            .filter((group) => group.collapsed)
            .map((group) => {
              const bounds = groupBounds(group, props.state.agents);
              if (!bounds) return null;
              const members = props.state.agents.filter((agent) => agent.groupId === group.id);
              return (
                <button
                  key={`collapsed-${group.id}`}
                  type="button"
                  className="absolute flex h-16 w-64 flex-col items-start justify-center rounded-xl border border-white/15 bg-[#0c1322]/90 px-4 text-left shadow-xl"
                  style={{ left: bounds.x, top: bounds.y + 22 }}
                  onClick={() => props.onToggleGroup(group.id)}
                >
                  <span className="text-2xs font-semibold" style={{ color: group.color }}>
                    {group.name}
                  </span>
                  <span className="text-3xs text-white/50">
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
              childCount={
                props.state.agents.filter((candidate) => candidate.parentId === agent.id).length
              }
              dependencies={
                props.state.edges.filter(
                  (edge) => edge.target === agent.id && edge.kind === "dependency",
                ).length
              }
              selected={props.selectedIds.has(agent.id)}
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
              onQuickPause={() => props.onPauseAgent(agent.id)}
              onQuickRun={() => props.onRunAgent(agent.id)}
            />
          ))}
        </div>

        {visibleAgents.length === 0 ? (
          <div className="pointer-events-none absolute inset-0 grid place-items-center">
            <div className="max-w-sm rounded-2xl border border-white/10 bg-[#0b1120]/80 px-6 py-5 text-center">
              <p className="text-sm font-medium text-white">
                <T>Your agent canvas is empty</T>
              </p>
              <p className="mt-1 text-xs text-white/55">
                <T>Create an agent or start from a template to build your team.</T>
              </p>
            </div>
          </div>
        ) : null}

        <div className="pointer-events-none absolute bottom-3 left-3 rounded-md border border-white/10 bg-black/35 px-2 py-1 text-3xs text-white/45 backdrop-blur">
          {gt("Drag to select · Space or middle-drag to pan · Wheel to zoom")}
        </div>
      </div>
    );
  },
);
