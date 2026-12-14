import { describe, expect, it } from "vite-plus/test";

import { NODE_HEIGHT, NODE_WIDTH } from "./types";
import { createAgent } from "./workspaceData";
import { viewportShowsAnyAgent } from "./viewportFit";

const canvas = { width: 900, height: 600 };
const agent = (at: { x: number; y: number }) => ({
  ...createAgent({ name: "Builder", x: at.x, y: at.y }),
});

describe("viewportShowsAnyAgent", () => {
  it("sees a card the viewport shows whole", () => {
    expect(
      viewportShowsAnyAgent({ x: 0, y: 0, zoom: 1 }, canvas, [agent({ x: 100, y: 100 })]),
    ).toBe(true);
  });

  it("misses a card far below the viewport", () => {
    expect(
      viewportShowsAnyAgent({ x: 0, y: 0, zoom: 1 }, canvas, [agent({ x: 80, y: 4200 })]),
    ).toBe(false);
  });

  it("misses a card showing only its bottom edge", () => {
    const top = -NODE_HEIGHT + 10;
    expect(viewportShowsAnyAgent({ x: 0, y: top, zoom: 1 }, canvas, [agent({ x: 0, y: 0 })])).toBe(
      false,
    );
  });

  it("misses a card showing only a sliver of its left edge", () => {
    expect(
      viewportShowsAnyAgent({ x: -NODE_WIDTH + 20, y: 0, zoom: 1 }, canvas, [
        agent({ x: 0, y: 0 }),
      ]),
    ).toBe(false);
  });

  it("counts a card when half of it is visible", () => {
    expect(
      viewportShowsAnyAgent({ x: 0, y: -NODE_HEIGHT / 2, zoom: 1 }, canvas, [
        agent({ x: 0, y: 0 }),
      ]),
    ).toBe(true);
  });

  it("follows the zoom", () => {
    expect(
      viewportShowsAnyAgent({ x: 0, y: 0, zoom: 0.5 }, canvas, [agent({ x: 1900, y: 800 })]),
    ).toBe(false);
    expect(
      viewportShowsAnyAgent({ x: 0, y: 0, zoom: 0.25 }, canvas, [agent({ x: 1900, y: 800 })]),
    ).toBe(true);
  });

  it("uses a collapsed card's shorter height", () => {
    const nearBottom = agent({ x: 0, y: 550 });
    expect(viewportShowsAnyAgent({ x: 0, y: 0, zoom: 1 }, canvas, [nearBottom])).toBe(false);
    expect(
      viewportShowsAnyAgent({ x: 0, y: 0, zoom: 1 }, canvas, [{ ...nearBottom, collapsed: true }]),
    ).toBe(true);
  });

  it("has nothing to show when there are no agents", () => {
    expect(viewportShowsAnyAgent({ x: 0, y: 0, zoom: 1 }, canvas, [])).toBe(false);
  });

  it("has nothing to show in a zero-sized canvas", () => {
    expect(
      viewportShowsAnyAgent({ x: 0, y: 0, zoom: 1 }, { width: 0, height: 0 }, [
        agent({ x: 0, y: 0 }),
      ]),
    ).toBe(false);
  });
});
