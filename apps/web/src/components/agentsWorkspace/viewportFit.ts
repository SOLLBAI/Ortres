import {
  NODE_COLLAPSED_HEIGHT,
  NODE_HEIGHT,
  NODE_WIDTH,
  type WorkspaceAgent,
  type WorkspaceViewport,
} from "./types";

/** A card counts as on screen only when at least this much of it sits inside the canvas. */
const MIN_VISIBLE_FRACTION = 0.5;

export interface CanvasSize {
  readonly width: number;
  readonly height: number;
}

function agentHeight(agent: WorkspaceAgent): number {
  return agent.collapsed ? NODE_COLLAPSED_HEIGHT : NODE_HEIGHT;
}

function agentIsOnScreen(
  viewport: WorkspaceViewport,
  size: CanvasSize,
  agent: WorkspaceAgent,
): boolean {
  if (size.width <= 0 || size.height <= 0) return false;
  const left = viewport.x + agent.x * viewport.zoom;
  const top = viewport.y + agent.y * viewport.zoom;
  const width = NODE_WIDTH * viewport.zoom;
  const height = agentHeight(agent) * viewport.zoom;
  const visibleWidth = Math.min(left + width, size.width) - Math.max(left, 0);
  const visibleHeight = Math.min(top + height, size.height) - Math.max(top, 0);
  return (
    visibleWidth >= width * MIN_VISIBLE_FRACTION && visibleHeight >= height * MIN_VISIBLE_FRACTION
  );
}

/** Whether the saved viewport already shows enough of a card to leave the view alone. */
export function viewportShowsAnyAgent(
  viewport: WorkspaceViewport,
  size: CanvasSize,
  agents: ReadonlyArray<WorkspaceAgent>,
): boolean {
  return agents.some((agent) => agentIsOnScreen(viewport, size, agent));
}
