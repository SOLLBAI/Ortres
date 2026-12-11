import { describe, expect, it } from "vite-plus/test";

import { FLEET_DEFAULTS, fleetWaitPlan, idleTimeoutMsEnv } from "./fleetTiming.ts";

describe("fleet benchmark timing", () => {
  it("keeps the default released-sampling window longer than the idle timeout", () => {
    expect(FLEET_DEFAULTS.settleSeconds).toBeGreaterThan(FLEET_DEFAULTS.idleTimeoutSeconds);
  });

  it("samples open sessions before waiting out the idle timeout", () => {
    const plan = fleetWaitPlan({
      idleTimeoutSeconds: 120,
      openSeconds: 15,
      releaseGraceSeconds: 15,
      settleSeconds: 180,
    });

    expect(plan.map((wait) => wait.phase)).toEqual(["sessions-open", "releasing", "released"]);
    expect(plan[1]?.seconds).toBe(120);
    expect(plan[2]?.seconds).toBe(180);
  });

  it("starts the released phase no earlier than the idle timeout plus grace", () => {
    const timing = {
      idleTimeoutSeconds: 20,
      openSeconds: 10,
      releaseGraceSeconds: 15,
      settleSeconds: 60,
    };
    const waitBeforeRelease = fleetWaitPlan(timing)
      .slice(0, 2)
      .reduce((seconds, wait) => seconds + wait.seconds, 0);

    expect(waitBeforeRelease).toBeGreaterThanOrEqual(
      timing.idleTimeoutSeconds + timing.releaseGraceSeconds,
    );
  });

  it("passes the idle timeout to the server in milliseconds", () => {
    expect(idleTimeoutMsEnv(20)).toBe("20000");
  });
});
