import { describe, expect, it } from "vite-plus/test";

import { panelTerminalsToAdopt } from "./panelTerminals";
import type { RightPanelSurface } from "../rightPanelStore";

function terminalSurface(
  id: string,
  terminalIds: ReadonlyArray<string>,
  activeTerminalId: string,
): Extract<RightPanelSurface, { kind: "terminal" }> {
  return {
    id: `terminal:${id}`,
    kind: "terminal",
    resourceId: id,
    terminalIds: [...terminalIds],
    activeTerminalId,
  };
}

describe("panelTerminalsToAdopt", () => {
  it("returns nothing when the panel has no terminal surfaces", () => {
    expect(
      panelTerminalsToAdopt({ surfaces: [{ id: "diff", kind: "diff" }], activeSurfaceId: "diff" }),
    ).toEqual({ terminalIds: [], activeTerminalId: null });
  });

  it("moves every panel shell into the drawer, keeping the panel's active one", () => {
    const first = terminalSurface("one", ["term-1", "term-2"], "term-1");
    const second = terminalSurface("two", ["term-3"], "term-3");
    expect(
      panelTerminalsToAdopt({
        surfaces: [{ id: "files", kind: "files" }, first, second],
        activeSurfaceId: second.id,
      }),
    ).toEqual({ terminalIds: ["term-1", "term-2", "term-3"], activeTerminalId: "term-3" });
  });

  it("falls back to the first terminal surface when the active surface is not a terminal", () => {
    const first = terminalSurface("one", ["term-1"], "term-1");
    const second = terminalSurface("two", ["term-2"], "term-2");
    expect(
      panelTerminalsToAdopt({
        surfaces: [first, second, { id: "diff", kind: "diff" }],
        activeSurfaceId: "diff",
      }),
    ).toEqual({ terminalIds: ["term-1", "term-2"], activeTerminalId: "term-1" });
  });

  it("does not duplicate a shell shown by two surfaces", () => {
    expect(
      panelTerminalsToAdopt({
        surfaces: [
          terminalSurface("one", ["term-1"], "term-1"),
          terminalSurface("two", ["term-1"], "term-1"),
        ],
        activeSurfaceId: "terminal:two",
      }),
    ).toEqual({ terminalIds: ["term-1"], activeTerminalId: "term-1" });
  });
});
