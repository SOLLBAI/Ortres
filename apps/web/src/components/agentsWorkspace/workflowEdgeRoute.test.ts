import { describe, expect, it } from "vite-plus/test";

import { LANE_SPACING, edgeLanes, routeEdge } from "./workflowEdgeRoute";

const card = (x: number, y: number) => ({ x, y, width: 200, height: 100 });

/** The first and last points of a path. */
function ends(path: string): { start: [number, number]; end: [number, number] } {
  const numbers = path.match(/-?\d+(\.\d+)?/g)!.map(Number);
  return {
    start: [numbers[0]!, numbers[1]!],
    end: [numbers.at(-2)!, numbers.at(-1)!],
  };
}

describe("routeEdge", () => {
  it("runs from the right side to the left side when the target is to the right", () => {
    const { start, end } = ends(routeEdge(card(0, 0), card(400, 200)).path);
    expect(start).toEqual([200, 50]);
    expect(end).toEqual([400, 250]);
  });

  it("returns a result from the left side when the target is to the left", () => {
    const { start, end } = ends(routeEdge(card(400, 200), card(0, 0)).path);
    expect(start).toEqual([400, 250]);
    expect(end).toEqual([200, 50]);
  });

  it("runs bottom to top between stacked cards instead of looping around them", () => {
    const { start, end } = ends(routeEdge(card(0, 0), card(50, 300)).path);
    expect(start).toEqual([100, 100]);
    expect(end).toEqual([150, 300]);
  });

  it("uses only straight segments and rounded corners", () => {
    expect(routeEdge(card(0, 0), card(400, 200)).path).not.toContain("C");
    expect(routeEdge(card(0, 0), card(400, 200)).path).toContain("Q");
  });

  it("keeps a lane inside the card", () => {
    const { start } = ends(routeEdge(card(0, 0), card(400, 0), 500).path);
    expect(start[1]).toBeLessThanOrEqual(100);
  });
});

describe("edgeLanes", () => {
  it("gives a hand-off and its result opposite lanes", () => {
    const lanes = edgeLanes([
      { id: "handoff", source: "a", target: "b" },
      { id: "result", source: "b", target: "a" },
      { id: "other", source: "b", target: "c" },
    ]);
    expect(lanes.get("handoff")).toBe(-LANE_SPACING / 2);
    expect(lanes.get("result")).toBe(LANE_SPACING / 2);
    expect(lanes.get("other")).toBe(0);
  });
});
