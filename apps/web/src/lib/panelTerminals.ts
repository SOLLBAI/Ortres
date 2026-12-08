import type { RightPanelSurface, ThreadRightPanelState } from "../rightPanelStore";

export interface AdoptedPanelTerminals {
  /** Every shell the panel shows, in surface order and without duplicates. */
  readonly terminalIds: ReadonlyArray<string>;
  /** The terminal the panel had focused: the drawer should focus it too. */
  readonly activeTerminalId: string | null;
}

/**
 * The panel's terminal surfaces flattened into the shells a drawer can own. Called before the
 * drawer opens so its shells move across instead of their surfaces being dropped (which hid the
 * shells while they kept running, and then launched another one).
 */
export function panelTerminalsToAdopt(
  state: Pick<ThreadRightPanelState, "surfaces" | "activeSurfaceId">,
): AdoptedPanelTerminals {
  const surfaces = state.surfaces.filter(
    (surface): surface is Extract<RightPanelSurface, { kind: "terminal" }> =>
      surface.kind === "terminal",
  );
  if (surfaces.length === 0) return { terminalIds: [], activeTerminalId: null };
  const activeSurface =
    surfaces.find((surface) => surface.id === state.activeSurfaceId) ?? surfaces[0]!;
  return {
    terminalIds: [...new Set(surfaces.flatMap((surface) => surface.terminalIds))],
    activeTerminalId: activeSurface.activeTerminalId,
  };
}
