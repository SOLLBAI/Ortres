import { describe, expect, it } from "vite-plus/test";

import { runtimeModeForExecutionMode } from "./executionMode";

describe("runtimeModeForExecutionMode", () => {
  it("maps every execution mode to a runtime mode", () => {
    expect(runtimeModeForExecutionMode("manual")).toBe("approval-required");
    expect(runtimeModeForExecutionMode("supervised")).toBe("auto-accept-edits");
    expect(runtimeModeForExecutionMode("autonomous")).toBe("full-access");
  });
});
