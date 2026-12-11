export const FLEET_DEFAULTS = {
  threads: 100,
  launchConcurrency: 16,
  turnSeconds: 120,
  chunkMs: 200,
  idleSeconds: 10,
  idleTimeoutSeconds: 120,
  openSeconds: 15,
  releaseGraceSeconds: 15,
  settleSeconds: 180,
  sampleMs: 2000,
} as const;

export interface FleetTiming {
  readonly idleTimeoutSeconds: number;
  readonly openSeconds: number;
  readonly releaseGraceSeconds: number;
  readonly settleSeconds: number;
}

export interface FleetWait {
  readonly phase: "sessions-open" | "releasing" | "released";
  readonly seconds: number;
}

// A turn is only "released" after the server's idle timeout. Measure sessions while they are still
// open first, then wait out the timeout plus a grace period before sampling the released state.
export function fleetWaitPlan(timing: FleetTiming): ReadonlyArray<FleetWait> {
  const releasedAt = timing.idleTimeoutSeconds + timing.releaseGraceSeconds;
  return [
    { phase: "sessions-open", seconds: timing.openSeconds },
    { phase: "releasing", seconds: Math.max(0, releasedAt - timing.openSeconds) },
    { phase: "released", seconds: timing.settleSeconds },
  ];
}

export function idleTimeoutMsEnv(idleTimeoutSeconds: number): string {
  return `${Math.round(idleTimeoutSeconds * 1000)}`;
}
