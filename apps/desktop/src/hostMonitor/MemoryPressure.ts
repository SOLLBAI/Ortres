// @effect-diagnostics nodeBuiltinImport:off - Reads system memory, which Electron does not expose per sample.
import type { DesktopMemoryPressureLevel } from "@t3tools/contracts";
import * as Config from "effect/Config";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as NodeOS from "node:os";

/** A share of free memory below which the level rises, and the share it must recover to fall. */
export const MEMORY_PRESSURE_THRESHOLDS = {
  elevatedBelow: 0.15,
  elevatedClearsAt: 0.18,
  criticalBelow: 0.07,
  criticalClearsAt: 0.09,
} as const;

/** How often the host monitor samples while the level is not normal. */
export const PRESSURE_SAMPLE_INTERVAL = Duration.seconds(5);

/** Set to a percentage, such as 5, to make the monitor read that share of memory as free. */
export const SIMULATED_FREE_MEMORY_ENV = "T3CODE_SIMULATE_FREE_MEMORY_PERCENT";

export interface SystemMemoryReading {
  readonly freeBytes: number;
  readonly totalBytes: number;
}

/**
 * The next level for a free-memory share. Each level is entered below its threshold and left only
 * once memory recovers past a higher one, so a reading hovering at a threshold does not flap.
 */
export function nextMemoryPressureLevel(
  previous: DesktopMemoryPressureLevel,
  freeRatio: number,
): DesktopMemoryPressureLevel {
  const { elevatedBelow, elevatedClearsAt, criticalBelow, criticalClearsAt } =
    MEMORY_PRESSURE_THRESHOLDS;
  if (!Number.isFinite(freeRatio)) return previous;
  if (freeRatio < criticalBelow) return "critical";
  if (previous === "critical" && freeRatio < criticalClearsAt) return "critical";
  if (freeRatio < elevatedBelow) return "elevated";
  if (previous !== "normal" && freeRatio < elevatedClearsAt) return "elevated";
  return "normal";
}

export function freeMemoryRatio(reading: SystemMemoryReading): number {
  return reading.totalBytes > 0 ? reading.freeBytes / reading.totalBytes : Number.NaN;
}

/** Parses the simulation override; anything but a percentage from 0 to 100 is ignored. */
export function simulatedFreePercent(value: string | undefined): number | null {
  if (value === undefined || value.trim() === "") return null;
  const percent = Number(value);
  return Number.isFinite(percent) && percent >= 0 && percent <= 100 ? percent : null;
}

const simulatedFreePercentConfig = Config.String(SIMULATED_FREE_MEMORY_ENV).pipe(
  Config.option,
  Config.map((value) => simulatedFreePercent(Option.getOrUndefined(value))),
);

export const readSystemMemory: Effect.Effect<SystemMemoryReading> = Effect.gen(function* () {
  const simulated = yield* simulatedFreePercentConfig.pipe(Effect.orElseSucceed(() => null));
  const totalBytes = NodeOS.totalmem();
  return {
    totalBytes,
    freeBytes: simulated === null ? NodeOS.freemem() : Math.round((totalBytes * simulated) / 100),
  };
});
