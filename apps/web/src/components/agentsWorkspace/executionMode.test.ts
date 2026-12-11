import { describe, expect, it } from "vite-plus/test";

import {
  resolveExecutionMode,
  runtimeModeForExecutionMode,
  teamAccessState,
} from "./executionMode";

describe("resolveExecutionMode", () => {
  it("lets an explicit member choice win over the team default", () => {
    expect(
      resolveExecutionMode(
        { executionMode: "manual", followsTeamAccess: false },
        { defaultExecutionMode: "autonomous" },
      ),
    ).toBe("manual");
  });

  it("takes the team default for a member following the team", () => {
    expect(
      resolveExecutionMode(
        { executionMode: "supervised", followsTeamAccess: true },
        { defaultExecutionMode: "autonomous" },
      ),
    ).toBe("autonomous");
  });

  it("falls back to the member's own value when the team has no default", () => {
    expect(resolveExecutionMode({ executionMode: "manual", followsTeamAccess: true }, {})).toBe(
      "manual",
    );
    expect(resolveExecutionMode({ executionMode: "manual", followsTeamAccess: true }, null)).toBe(
      "manual",
    );
  });

  it("maps the resolved level to the provider runtime modes the composer shows", () => {
    expect(runtimeModeForExecutionMode("manual")).toBe("approval-required");
    expect(runtimeModeForExecutionMode("supervised")).toBe("auto-accept-edits");
    expect(runtimeModeForExecutionMode("autonomous")).toBe("full-access");
    expect(
      runtimeModeForExecutionMode(
        resolveExecutionMode(
          { executionMode: "supervised", followsTeamAccess: true },
          { defaultExecutionMode: "manual" },
        ),
      ),
    ).toBe("approval-required");
  });
});

describe("teamAccessState", () => {
  const team = { defaultExecutionMode: "autonomous" as const };
  it("shows the level every member runs with", () => {
    expect(
      teamAccessState(
        [{ executionMode: "manual", followsTeamAccess: true }, { executionMode: "autonomous" }],
        team,
      ),
    ).toBe("autonomous");
  });
  it("is mixed while members differ", () => {
    expect(
      teamAccessState([{ executionMode: "manual" }, { executionMode: "supervised" }], team),
    ).toBe("mixed");
  });
  it("falls back to the team default, then supervised, with no members", () => {
    expect(teamAccessState([], team)).toBe("autonomous");
    expect(teamAccessState([], null)).toBe("supervised");
  });
});
