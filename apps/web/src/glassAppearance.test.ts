import { describe, expect, it } from "vite-plus/test";

import { glassOpacityCssValue } from "./glassAppearance";

describe("glassOpacityCssValue", () => {
  it("formats a usable setting as a CSS percentage", () => {
    expect(glassOpacityCssValue(80)).toBe("80%");
    expect(glassOpacityCssValue(40)).toBe("40%");
    expect(glassOpacityCssValue(100)).toBe("100%");
    expect(glassOpacityCssValue(80.4)).toBe("80%");
  });

  it("rejects values that would invalidate every glass fill", () => {
    expect(glassOpacityCssValue(undefined)).toBeNull();
    expect(glassOpacityCssValue(null)).toBeNull();
    expect(glassOpacityCssValue(Number.NaN)).toBeNull();
    expect(glassOpacityCssValue(Number.POSITIVE_INFINITY)).toBeNull();
    expect(glassOpacityCssValue(-1)).toBeNull();
    expect(glassOpacityCssValue(101)).toBeNull();
    expect(glassOpacityCssValue("80")).toBeNull();
  });
});
