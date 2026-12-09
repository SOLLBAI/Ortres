import { describe, expect, it } from "vite-plus/test";

import {
  freeMemoryRatio,
  nextMemoryPressureLevel,
  simulatedFreePercent,
} from "./MemoryPressure.ts";

describe("nextMemoryPressureLevel", () => {
  it("rises to elevated below 15% free and to critical below 7%", () => {
    expect(nextMemoryPressureLevel("normal", 0.5)).toBe("normal");
    expect(nextMemoryPressureLevel("normal", 0.149)).toBe("elevated");
    expect(nextMemoryPressureLevel("normal", 0.069)).toBe("critical");
    expect(nextMemoryPressureLevel("elevated", 0.069)).toBe("critical");
  });

  it("stays elevated until free memory recovers past 18%", () => {
    expect(nextMemoryPressureLevel("elevated", 0.15)).toBe("elevated");
    expect(nextMemoryPressureLevel("elevated", 0.179)).toBe("elevated");
    expect(nextMemoryPressureLevel("elevated", 0.18)).toBe("normal");
  });

  it("stays critical until free memory recovers past 9%, then steps down through elevated", () => {
    expect(nextMemoryPressureLevel("critical", 0.07)).toBe("critical");
    expect(nextMemoryPressureLevel("critical", 0.089)).toBe("critical");
    expect(nextMemoryPressureLevel("critical", 0.09)).toBe("elevated");
    expect(nextMemoryPressureLevel("critical", 0.17)).toBe("elevated");
    expect(nextMemoryPressureLevel("critical", 0.2)).toBe("normal");
  });

  it("does not flap for a reading hovering at a threshold", () => {
    const readings = [0.149, 0.151, 0.149, 0.152, 0.15];
    let level = nextMemoryPressureLevel("normal", readings[0]!);
    for (const reading of readings.slice(1)) level = nextMemoryPressureLevel(level, reading);
    expect(level).toBe("elevated");
  });

  it("keeps the previous level for an unreadable total", () => {
    expect(
      nextMemoryPressureLevel("elevated", freeMemoryRatio({ freeBytes: 1, totalBytes: 0 })),
    ).toBe("elevated");
  });
});

describe("simulatedFreePercent", () => {
  it("accepts a percentage and ignores anything else", () => {
    expect(simulatedFreePercent("5")).toBe(5);
    expect(simulatedFreePercent("0")).toBe(0);
    expect(simulatedFreePercent(undefined)).toBeNull();
    expect(simulatedFreePercent("")).toBeNull();
    expect(simulatedFreePercent("abc")).toBeNull();
    expect(simulatedFreePercent("150")).toBeNull();
  });
});
