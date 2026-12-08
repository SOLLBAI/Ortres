import { describe, expect, it } from "vite-plus/test";

import { acpTextFlushIntervalMs } from "./textFlushInterval.ts";

describe("acpTextFlushIntervalMs", () => {
  it("keeps 50 ms for up to 50 streams and grows to 1 s", () => {
    expect(acpTextFlushIntervalMs(0)).toBe(50);
    expect(acpTextFlushIntervalMs(50)).toBe(50);
    expect(acpTextFlushIntervalMs(51)).toBe(100);
    expect(acpTextFlushIntervalMs(500)).toBe(500);
    expect(acpTextFlushIntervalMs(5000)).toBe(1000);
  });
});
