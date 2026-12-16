import { describe, expect, it } from "vite-plus/test";

import { layoutWorkflowNodes } from "./teamWorkflow.ts";

describe("layoutWorkflowNodes", () => {
  it("wraps a wide fan-out into several columns so fit-to-view stays readable (#958)", () => {
    const ids = ["manager", ...Array.from({ length: 11 }, (_, index) => `member-${index}`)];
    const links = ids.slice(1).map((to) => ({ from: "manager", to }));
    const positions = layoutWorkflowNodes(ids, links);

    const memberPositions = ids.slice(1).map((id) => positions.get(id)!);
    // No visual column holds more than four cards, so the whole fan-out is at most
    // four rows tall instead of eleven.
    const rowsPerColumn = new Map<number, number>();
    for (const position of memberPositions) {
      rowsPerColumn.set(position.x, (rowsPerColumn.get(position.x) ?? 0) + 1);
    }
    expect([...rowsPerColumn.values()].every((count) => count <= 4)).toBe(true);
    expect(new Set(memberPositions.map((position) => position.x)).size).toBeGreaterThan(1);

    const height =
      Math.max(...memberPositions.map((position) => position.y)) -
      Math.min(...memberPositions.map((position) => position.y));
    expect(height).toBeLessThanOrEqual(3 * 170);

    // The manager keeps the first column, alone.
    expect(positions.get("manager")).toEqual({ x: 80, y: 80 });
    expect(memberPositions.every((position) => position.x > 80)).toBe(true);
  });

  it("keeps small teams on the familiar one-column-per-level layout", () => {
    const positions = layoutWorkflowNodes(
      ["manager", "first", "second"],
      [
        { from: "manager", to: "first" },
        { from: "manager", to: "second" },
      ],
    );
    expect(positions.get("manager")).toEqual({ x: 80, y: 80 });
    expect(positions.get("first")).toEqual({ x: 380, y: 80 });
    expect(positions.get("second")).toEqual({ x: 380, y: 250 });
  });

  it("starts the next level after every wrapped column of the level before it", () => {
    const members = Array.from({ length: 5 }, (_, index) => `member-${index}`);
    const ids = ["manager", ...members, "lead"];
    const positions = layoutWorkflowNodes(ids, [
      ...members.map((to) => ({ from: "manager", to })),
      { from: "member-0", to: "lead" },
    ]);
    // Five members wrap to two visual columns (4 + 1), so the next level starts past both.
    expect(positions.get("lead")!.x).toBe(80 + 3 * 300);
  });
});
