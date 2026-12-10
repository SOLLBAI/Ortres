import { describe, expect, it } from "vite-plus/test";

import {
  applyOrtresEnvAliases,
  legacyEnvName,
  ortresEnvName,
  readConfiguredHome,
  resetOrtresEnvWarning,
} from "./ortresEnv.ts";

describe("ortresEnv", () => {
  it("maps between the new and legacy names", () => {
    expect(ortresEnvName("T3CODE_HOME")).toBe("ORTRES_HOME");
    expect(legacyEnvName("ORTRES_PORT")).toBe("T3CODE_PORT");
  });

  it("lets the new name win and keeps the legacy readers working", () => {
    const env: Record<string, string | undefined> = {
      ORTRES_HOME: "/new",
      T3CODE_HOME: "/old",
    };
    const result = applyOrtresEnvAliases(env, () => {});
    expect(env.T3CODE_HOME).toBe("/new");
    expect(env.ORTRES_HOME).toBe("/new");
    expect(result.overridden).toEqual(["T3CODE_HOME"]);
  });

  it("copies a legacy-only value forward and warns once", () => {
    resetOrtresEnvWarning();
    const warnings: string[] = [];
    const env: Record<string, string | undefined> = { T3CODE_PORT: "3773" };
    const result = applyOrtresEnvAliases(env, (message) => warnings.push(message));
    expect(env.ORTRES_PORT).toBe("3773");
    expect(result.legacyOnly).toEqual(["T3CODE_PORT"]);
    expect(warnings).toHaveLength(1);
    expect(warnings[0]).toContain("T3CODE_PORT -> ORTRES_PORT");

    applyOrtresEnvAliases({ T3CODE_HOST: "127.0.0.1" }, (message) => warnings.push(message));
    expect(warnings).toHaveLength(1);
  });

  it("reads either home name, preferring the new one", () => {
    expect(readConfiguredHome({ ORTRES_HOME: "/new", T3CODE_HOME: "/old" })).toBe("/new");
    expect(readConfiguredHome({ T3CODE_HOME: " /old " })).toBe("/old");
    expect(readConfiguredHome({ ORTRES_HOME: "  " })).toBeUndefined();
  });
});
