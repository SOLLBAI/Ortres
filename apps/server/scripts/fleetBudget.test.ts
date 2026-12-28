import { describe, expect, it } from "vite-plus/test";

import { uiBudgetFailures, fleetBudgetFailures } from "./fleetBudget.ts";

const within = {
  memoryBudgetMB: 4800,
  peakTotalMB: 3000,
  cpuBudgetPercent: 60,
  avgRunningCpuPercent: 8,
  peakByBucketMB: { backend: 2000, agent: 1000 },
};

describe("fleetBudgetFailures", () => {
  it("passes when both budgets hold", () => {
    expect(fleetBudgetFailures(within)).toEqual([]);
  });

  it("names the over-budget memory buckets, largest first", () => {
    const failures = fleetBudgetFailures({
      ...within,
      peakTotalMB: 6200,
      peakByBucketMB: { agent: 1400, backend: 4600, conhost: 200 },
    });
    expect(failures).toEqual([
      "memory budget exceeded: peak 6200 MB > budget 4800 MB (largest: backend 4600 MB, agent 1400 MB, conhost 200 MB)",
    ]);
  });

  it("fails when the average running CPU is over budget", () => {
    const failures = fleetBudgetFailures({ ...within, avgRunningCpuPercent: 75 });
    expect(failures).toEqual(["cpu budget exceeded: avg running 75% > budget 60%"]);
  });

  it("fails when no running-phase CPU samples were taken", () => {
    const failures = fleetBudgetFailures({ ...within, avgRunningCpuPercent: null });
    expect(failures).toEqual(["cpu budget unchecked: no running-phase samples"]);
  });

  it("reports both failures together", () => {
    const failures = fleetBudgetFailures({
      ...within,
      peakTotalMB: 9000,
      avgRunningCpuPercent: 90,
    });
    expect(failures).toHaveLength(2);
  });
});

describe("uiBudgetFailures", () => {
  const budget = { rendererMB: 250, backendMB: 400 };

  it("passes at the budget and names only what is over it", () => {
    expect(uiBudgetFailures(budget, { rendererMB: 250, backendMB: 400 })).toEqual([]);
    expect(uiBudgetFailures(budget, { rendererMB: 251, backendMB: 399 })).toEqual([
      "renderer memory budget exceeded: 251 MB > budget 250 MB",
    ]);
  });
});
