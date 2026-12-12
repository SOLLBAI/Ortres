import { describe, expect, it } from "vite-plus/test";

import { deputyInstructions } from "./deputyPolicy";

describe("how much the manager hands out", () => {
  it("does small or single work itself and splits only large work", () => {
    for (const policy of ["decide", "ask", "balanced"] as const) {
      const text = deputyInstructions(policy as never);
      expect(text).toContain("Size the work before you hand any of it out");
      expect(text).toContain("read it yourself and answer");
      expect(text).toContain("never bring a member in just so it has something to do");
    }
  });
});
