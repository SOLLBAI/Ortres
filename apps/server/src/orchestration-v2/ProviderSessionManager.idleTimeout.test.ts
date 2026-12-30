import { describe, expect, it } from "vite-plus/test";

import { providerIdleTimeoutMs } from "./ProviderSessionManager.ts";

describe("providerIdleTimeoutMs", () => {
  it("keeps a team member's session loaded for 20 minutes", () => {
    expect(
      providerIdleTimeoutMs({
        configuredMs: undefined,
        supportsNativeResume: true,
        teamMember: true,
      }),
    ).toBe(20 * 60 * 1000);
    expect(
      providerIdleTimeoutMs({
        configuredMs: undefined,
        supportsNativeResume: false,
        teamMember: true,
      }),
    ).toBe(20 * 60 * 1000);
  });

  it("keeps the defaults for other sessions", () => {
    expect(
      providerIdleTimeoutMs({
        configuredMs: undefined,
        supportsNativeResume: true,
        teamMember: false,
      }),
    ).toBe(2 * 60 * 1000);
    expect(
      providerIdleTimeoutMs({
        configuredMs: undefined,
        supportsNativeResume: false,
        teamMember: false,
      }),
    ).toBe(5 * 60 * 1000);
  });

  it("lets the operator's setting win, team member or not", () => {
    expect(
      providerIdleTimeoutMs({ configuredMs: 30_000, supportsNativeResume: true, teamMember: true }),
    ).toBe(30_000);
  });
});
