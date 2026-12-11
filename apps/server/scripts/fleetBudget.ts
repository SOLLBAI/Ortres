/** Budget verdicts for fleet-metrics: one short line per bucket over budget. */
export interface FleetBudgetInput {
  readonly memoryBudgetMB: number;
  readonly peakTotalMB: number;
  readonly cpuBudgetPercent: number;
  readonly avgRunningCpuPercent: number | null;
  readonly peakByBucketMB: Readonly<Record<string, number>>;
}

/**
 * Names the buckets over budget, memory first. Empty when both budgets hold.
 * The CPU bucket only fails on a measured average over the budget; no samples
 * is reported as a failure too, since the run then proves nothing about CPU.
 */
export function fleetBudgetFailures(input: FleetBudgetInput): ReadonlyArray<string> {
  const failures: Array<string> = [];
  if (input.peakTotalMB > input.memoryBudgetMB) {
    const buckets = Object.entries(input.peakByBucketMB)
      .sort(([, left], [, right]) => right - left)
      .slice(0, 3)
      .map(([name, mb]) => `${name} ${mb} MB`)
      .join(", ");
    failures.push(
      `memory budget exceeded: peak ${input.peakTotalMB} MB > budget ${input.memoryBudgetMB} MB` +
        (buckets === "" ? "" : ` (largest: ${buckets})`),
    );
  }
  if (input.avgRunningCpuPercent === null) {
    failures.push("cpu budget unchecked: no running-phase samples");
  } else if (input.avgRunningCpuPercent > input.cpuBudgetPercent) {
    failures.push(
      `cpu budget exceeded: avg running ${Math.round(input.avgRunningCpuPercent)}% > budget ${input.cpuBudgetPercent}%`,
    );
  }
  return failures;
}
