import { describe, expect, it } from "vite-plus/test";

import { MARKETPLACE_CATALOG } from "./catalog.ts";

describe("marketplace catalog summaries", () => {
  it("describes what each integration does, not a connected status (#960)", () => {
    for (const item of MARKETPLACE_CATALOG.filter((entry) => entry.category === "integration")) {
      expect(item.summary, item.id).not.toMatch(/verified/i);
      expect(item.summary, item.id).not.toMatch(/token stored/i);
      expect(item.summary.length, item.id).toBeGreaterThan(20);
    }
  });
});
