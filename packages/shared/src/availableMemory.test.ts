import { describe, expect, it } from "vite-plus/test";

import { darwinAvailableMemory, linuxMemAvailableBytes } from "./availableMemory.ts";

const VM_STAT = `Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                              12345.
Pages active:                           500000.
Pages inactive:                          67890.
Pages speculative:                        1111.
Pages throttled:                               0.
Pages wired down:                       200000.
`;

describe("darwinAvailableMemory", () => {
  it("sums free, inactive, and speculative pages, which freemem() excludes", () => {
    expect(darwinAvailableMemory(VM_STAT)).toBe((12345 + 67890 + 1111) * 16384);
  });

  it("returns null when a needed line is missing", () => {
    expect(darwinAvailableMemory(VM_STAT.replace("Pages inactive:", "Pages gone:"))).toBeNull();
    expect(darwinAvailableMemory("")).toBeNull();
  });
});

describe("linuxMemAvailableBytes", () => {
  it("converts MemAvailable from kB to bytes", () => {
    expect(
      linuxMemAvailableBytes("MemTotal: 16384000 kB\nMemFree: 1000 kB\nMemAvailable: 8000000 kB\n"),
    ).toBe(8_000_000 * 1024);
  });

  it("returns null without a MemAvailable line", () => {
    expect(linuxMemAvailableBytes("MemFree: 1000 kB\n")).toBeNull();
    expect(linuxMemAvailableBytes("")).toBeNull();
  });
});
