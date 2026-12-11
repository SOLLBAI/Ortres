// @effect-diagnostics nodeBuiltinImport:off - Reads system memory, which Electron does not expose per sample.
import * as NodeChildProcess from "node:child_process";
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodeUtil from "node:util";
import type { DesktopMemoryPressureLevel } from "@ortres/contracts";
import { darwinAvailableMemory, linuxMemAvailableBytes } from "@ortres/shared/availableMemory";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Config from "effect/Config";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";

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
export const SIMULATED_FREE_MEMORY_ENV = "ORTRES_SIMULATE_FREE_MEMORY_PERCENT";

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

const execFileAsync = NodeUtil.promisify(NodeChildProcess.execFile);

/**
 * Reclaimable memory per platform, falling back to `os.freemem()` (already
 * standby-inclusive on Windows) when the platform figure cannot be read.
 */
const readAvailableBytes = async (platform: NodeJS.Platform): Promise<number> => {
  const fallback = NodeOS.freemem();
  if (platform === "linux") {
    const meminfo = await NodeFSP.readFile("/proc/meminfo", "utf8").catch(() => "");
    return linuxMemAvailableBytes(meminfo) ?? fallback;
  }
  if (platform === "darwin") {
    const output = await execFileAsync("/usr/bin/vm_stat", [], { timeout: 1000 })
      .then(({ stdout }) => stdout.toString())
      .catch(() => "");
    return darwinAvailableMemory(output) ?? fallback;
  }
  return fallback;
};

export const readSystemMemory: Effect.Effect<SystemMemoryReading> = Effect.gen(function* () {
  const simulated = yield* simulatedFreePercentConfig.pipe(Effect.orElseSucceed(() => null));
  const platform = yield* HostProcess.Platform;
  const totalBytes = NodeOS.totalmem();
  const freeBytes =
    simulated === null
      ? yield* Effect.promise(() => readAvailableBytes(platform))
      : Math.round((totalBytes * simulated) / 100);
  return { totalBytes, freeBytes };
  // oxlint-disable-next-line t3code/no-global-process-runtime -- This standalone reading's default platform, matching the HostProcess.Platform reference default.
}).pipe(Effect.provideService(HostProcess.Platform, NodeOS.platform()));
