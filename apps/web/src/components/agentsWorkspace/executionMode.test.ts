import { describe, expect, it } from "vite-plus/test";

import {
  DEFAULT_EXECUTION_MODE,
  followsTeamExecutionMode,
  resolveExecutionMode,
  runtimeModeForExecutionMode,
  teamExecutionMode,
} from "./executionMode";

describe("runtimeModeForExecutionMode", () => {
  it("maps every execution mode to a runtime mode", () => {
    expect(runtimeModeForExecutionMode("manual")).toBe("approval-required");
    expect(runtimeModeForExecutionMode("supervised")).toBe("auto-accept-edits");
    expect(runtimeModeForExecutionMode("autonomous")).toBe("full-access");
  });
});

describe("resolveExecutionMode", () => {
  it("prefers the member's own mode over the team's", () => {
    expect(
      resolveExecutionMode(
        { executionMode: "manual", executionModeSource: "member" },
        { executionMode: "autonomous" },
      ),
    ).toBe("manual");
  });

  it("lets a member follow the team value", () => {
    expect(
      resolveExecutionMode(
        { executionMode: "autonomous", executionModeSource: "team" },
        { executionMode: "manual" },
      ),
    ).toBe("manual");
  });

  it("falls back to the default when the team has no value", () => {
    expect(resolveExecutionMode({ executionModeSource: "team" }, {})).toBe(DEFAULT_EXECUTION_MODE);
    expect(resolveExecutionMode({}, null)).toBe(DEFAULT_EXECUTION_MODE);
  });

  it("knows which members follow the team", () => {
    expect(followsTeamExecutionMode({ executionModeSource: "team" }, {})).toBe(true);
    expect(followsTeamExecutionMode({ executionModeSource: "member" }, {})).toBe(false);
    expect(followsTeamExecutionMode({ executionModeSource: "team" }, null)).toBe(false);
  });
});

describe("a member's next turn", () => {
  it("starts in the resolved mode after a team change", () => {
    expect(
      runtimeModeForExecutionMode(
        resolveExecutionMode(
          { executionMode: "manual", executionModeSource: "team" },
          { executionMode: "autonomous" },
        ),
      ),
    ).toBe("full-access");
  });

  it("keeps an explicit member mode while the team changes", () => {
    expect(
      runtimeModeForExecutionMode(
        resolveExecutionMode(
          { executionMode: "manual", executionModeSource: "member" },
          { executionMode: "autonomous" },
        ),
      ),
    ).toBe("approval-required");
  });
});

describe("teamExecutionMode", () => {
  it("shows the team value when every member resolves to it", () => {
    expect(
      teamExecutionMode(
        [
          { executionMode: "manual", executionModeSource: "team" },
          { executionMode: "manual", executionModeSource: "team" },
        ],
        { executionMode: "manual" },
      ),
    ).toBe("manual");
  });

  it("shows mixed when members differ", () => {
    expect(
      teamExecutionMode(
        [
          { executionMode: "manual", executionModeSource: "member" },
          { executionMode: "autonomous", executionModeSource: "member" },
        ],
        { executionMode: "supervised" },
      ),
    ).toBe("mixed");
  });

  it("uses the team value for a team with no members yet", () => {
    expect(teamExecutionMode([], { executionMode: "autonomous" })).toBe("autonomous");
  });
});
