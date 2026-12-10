import { describe, expect, it } from "vite-plus/test";

import { nextRestoredName, normalizedName } from "./nameUniqueness";

describe("normalizedName", () => {
  it("trims and ignores case", () => {
    expect(normalizedName("  Development TEAM ")).toBe("development team");
  });
});

describe("nextRestoredName", () => {
  it("suffixes a restored name, then counts from two", () => {
    const taken = new Set(["development team (restored)", "development team (restored 2)"]);
    expect(nextRestoredName("Development Team", (name) => taken.has(normalizedName(name)))).toBe(
      "Development Team (restored 3)",
    );
  });

  it("uses the first restored name when it is free", () => {
    expect(nextRestoredName("Dev", () => false)).toBe("Dev (restored)");
  });
});
