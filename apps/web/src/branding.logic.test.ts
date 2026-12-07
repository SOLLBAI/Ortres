import { describe, expect, it } from "vite-plus/test";

import { resolveEnvironmentStagePill } from "./branding.logic";

describe("resolveEnvironmentStagePill", () => {
  it("shows the stage label only when the version pill is chosen", () => {
    expect(resolveEnvironmentStagePill({ mode: "pill", stageLabel: "Dev" })).toBe("Dev");
    expect(resolveEnvironmentStagePill({ mode: "pill", stageLabel: "Nightly" })).toBe("Nightly");
    expect(resolveEnvironmentStagePill({ mode: "artwork", stageLabel: "Dev" })).toBeNull();
    expect(resolveEnvironmentStagePill({ mode: "dev-artwork", stageLabel: "Dev" })).toBeNull();
    expect(resolveEnvironmentStagePill({ mode: "none", stageLabel: "Nightly" })).toBeNull();
  });

  it("has nothing to show on Latest or an unknown stage", () => {
    expect(resolveEnvironmentStagePill({ mode: "pill", stageLabel: "Latest" })).toBeNull();
    expect(resolveEnvironmentStagePill({ mode: "pill", stageLabel: "Beta" })).toBeNull();
    expect(resolveEnvironmentStagePill({ mode: "pill", stageLabel: "  " })).toBeNull();
  });
});
