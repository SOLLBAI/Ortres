/**
 * Link routing for the workflow canvas, in the style of diagram editors such as draw.io: a link
 * leaves the side of the card that faces the other card, runs in straight segments with rounded
 * corners, and links between the same two cards get their own lanes instead of piling up.
 */

export interface Box {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

export interface EdgeRoute {
  /** SVG path data, ending at the target's border so an end marker sits on the card edge. */
  readonly path: string;
  /** The middle of the route, where a label goes. */
  readonly label: { readonly x: number; readonly y: number };
}

/** Space a card needs from another before links run side by side rather than top to bottom. */
const SIDE_GAP = 24;
const CORNER_RADIUS = 10;
/** Distance between parallel links joining the same two cards. */
export const LANE_SPACING = 14;

type Point = readonly [number, number];

/** A polyline as a path whose corners are rounded, like draw.io's rounded orthogonal edges. */
function roundedPath(points: ReadonlyArray<Point>): string {
  const [first, ...rest] = points;
  if (first === undefined) return "";
  let path = `M ${first[0]} ${first[1]}`;
  for (let index = 0; index < rest.length; index += 1) {
    const corner = rest[index]!;
    const next = rest[index + 1];
    if (next === undefined) {
      path += ` L ${corner[0]} ${corner[1]}`;
      break;
    }
    const previous = index === 0 ? first : rest[index - 1]!;
    const inLength = Math.hypot(corner[0] - previous[0], corner[1] - previous[1]);
    const outLength = Math.hypot(next[0] - corner[0], next[1] - corner[1]);
    const radius = Math.min(CORNER_RADIUS, inLength / 2, outLength / 2);
    if (radius < 0.5) {
      path += ` L ${corner[0]} ${corner[1]}`;
      continue;
    }
    const before: Point = [
      corner[0] - ((corner[0] - previous[0]) / inLength) * radius,
      corner[1] - ((corner[1] - previous[1]) / inLength) * radius,
    ];
    const after: Point = [
      corner[0] + ((next[0] - corner[0]) / outLength) * radius,
      corner[1] + ((next[1] - corner[1]) / outLength) * radius,
    ];
    path += ` L ${before[0]} ${before[1]} Q ${corner[0]} ${corner[1]} ${after[0]} ${after[1]}`;
  }
  return path;
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

/**
 * Routes one link. `lane` shifts it sideways (in px) so links between the same pair of cards run
 * in parallel; it is kept inside the card so a link never starts off its edge.
 */
export function routeEdge(source: Box, target: Box, lane = 0): EdgeRoute {
  const sourceCenterY = source.y + source.height / 2;
  const targetCenterY = target.y + target.height / 2;
  const sourceCenterX = source.x + source.width / 2;
  const targetCenterX = target.x + target.width / 2;

  const targetIsRight = target.x >= source.x + source.width + SIDE_GAP;
  const targetIsLeft = target.x + target.width + SIDE_GAP <= source.x;
  if (targetIsRight || targetIsLeft) {
    const laneY = clamp(lane, -source.height / 2 + 12, source.height / 2 - 12);
    const sx = targetIsRight ? source.x + source.width : source.x;
    const tx = targetIsRight ? target.x : target.x + target.width;
    const sy = sourceCenterY + laneY;
    const ty = targetCenterY + clamp(lane, -target.height / 2 + 12, target.height / 2 - 12);
    const mx = (sx + tx) / 2 + lane;
    return {
      path: roundedPath([
        [sx, sy],
        [mx, sy],
        [mx, ty],
        [tx, ty],
      ]),
      label: { x: mx, y: (sy + ty) / 2 },
    };
  }

  // Cards overlap horizontally: run from the bottom of the upper card to the top of the lower one.
  const targetIsBelow = targetCenterY >= sourceCenterY;
  const sy = targetIsBelow ? source.y + source.height : source.y;
  const ty = targetIsBelow ? target.y : target.y + target.height;
  const sx = sourceCenterX + clamp(lane, -source.width / 2 + 12, source.width / 2 - 12);
  const tx = targetCenterX + clamp(lane, -target.width / 2 + 12, target.width / 2 - 12);
  const my = (sy + ty) / 2 + lane;
  return {
    path: roundedPath([
      [sx, sy],
      [sx, my],
      [tx, my],
      [tx, ty],
    ]),
    label: { x: (sx + tx) / 2, y: my },
  };
}

/**
 * The lane of each link: links joining the same two cards (either direction) spread out around
 * the centre line, so a hand-off and its result read as two separate arrows.
 */
export function edgeLanes(
  edges: ReadonlyArray<{ readonly id: string; readonly source: string; readonly target: string }>,
): ReadonlyMap<string, number> {
  const pairs = new Map<string, Array<{ id: string; forward: boolean }>>();
  for (const edge of edges) {
    const forward = edge.source < edge.target;
    const key = forward
      ? `${edge.source}\u0000${edge.target}`
      : `${edge.target}\u0000${edge.source}`;
    const list = pairs.get(key) ?? [];
    list.push({ id: edge.id, forward });
    pairs.set(key, list);
  }
  const lanes = new Map<string, number>();
  for (const list of pairs.values()) {
    // One direction first, so the two directions take opposite sides of the centre line.
    const ordered = [...list].sort(
      (a, b) => Number(b.forward) - Number(a.forward) || a.id.localeCompare(b.id),
    );
    ordered.forEach((entry, index) => {
      lanes.set(entry.id, (index - (ordered.length - 1) / 2) * LANE_SPACING);
    });
  }
  return lanes;
}
