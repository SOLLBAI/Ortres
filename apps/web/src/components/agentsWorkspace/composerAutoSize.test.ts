import { describe, expect, it } from "vite-plus/test";

import {
  clampComposerHeight,
  COMPOSER_MAX_HEIGHT_PX,
  COMPOSER_MIN_HEIGHT_PX,
} from "./composerAutoSize";

describe("clampComposerHeight", () => {
  it("keeps a draft shorter than one line at the compact minimum", () => {
    expect(clampComposerHeight(24)).toBe(COMPOSER_MIN_HEIGHT_PX);
  });

  it("returns the measured height between the minimum and the cap", () => {
    expect(clampComposerHeight(60)).toBe(60);
  });

  it("clamps tall content to the four-line maximum", () => {
    expect(clampComposerHeight(400)).toBe(COMPOSER_MAX_HEIGHT_PX);
  });

  it("honours explicit bounds", () => {
    expect(clampComposerHeight(50, 40, 100)).toBe(50);
    expect(clampComposerHeight(10, 40, 100)).toBe(40);
    expect(clampComposerHeight(500, 40, 100)).toBe(100);
  });

  it("falls back to the minimum for a non-finite measurement", () => {
    expect(clampComposerHeight(Number.NaN)).toBe(COMPOSER_MIN_HEIGHT_PX);
    expect(clampComposerHeight(Number.POSITIVE_INFINITY)).toBe(COMPOSER_MIN_HEIGHT_PX);
  });
});
