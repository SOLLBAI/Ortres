import { describe, expect, it } from "vite-plus/test";

import {
  DEFAULT_HARNESS_MEMORY_LIMIT_BYTES,
  defaultHarnessMemoryLimitBytes,
  harnessMemoryLimitBytes,
  wrapCommandForHarnessMemoryLimit,
} from "./harnessMemoryLimit.ts";

describe("harnessMemoryLimitBytes", () => {
  it("uses the default when the variable is absent or invalid", () => {
    const small = 8 * 1024 ** 3;
    expect(harnessMemoryLimitBytes({}, small)).toBe(DEFAULT_HARNESS_MEMORY_LIMIT_BYTES);
    expect(harnessMemoryLimitBytes({ T3_HARNESS_MEMORY_LIMIT_BYTES: "lots" }, small)).toBe(
      DEFAULT_HARNESS_MEMORY_LIMIT_BYTES,
    );
    expect(harnessMemoryLimitBytes({ T3_HARNESS_MEMORY_LIMIT_BYTES: "-1" }, small)).toBe(
      DEFAULT_HARNESS_MEMORY_LIMIT_BYTES,
    );
  });

  it("scales the default to half the machine's memory, never below 6 GiB", () => {
    expect(defaultHarnessMemoryLimitBytes(16 * 1024 ** 3)).toBe(8 * 1024 ** 3);
    expect(defaultHarnessMemoryLimitBytes(32 * 1024 ** 3)).toBe(16 * 1024 ** 3);
    expect(defaultHarnessMemoryLimitBytes(4 * 1024 ** 3)).toBe(DEFAULT_HARNESS_MEMORY_LIMIT_BYTES);
  });

  it("accepts a byte count and treats zero as disabled", () => {
    expect(harnessMemoryLimitBytes({ T3_HARNESS_MEMORY_LIMIT_BYTES: " 3221225472 " })).toBe(
      3_221_225_472,
    );
    expect(harnessMemoryLimitBytes({ T3_HARNESS_MEMORY_LIMIT_BYTES: "0" })).toBe(0);
  });
});

describe("wrapCommandForHarnessMemoryLimit", () => {
  it("runs the command through the supervisor with its parent and limit", () => {
    expect(
      wrapCommandForHarnessMemoryLimit({
        supervisorPath: "/opt/t3/t3-resource-monitor",
        limitBytes: 4_294_967_296,
        parentPid: 42,
        command: "/usr/bin/kilo",
        args: ["acp", "--stdio"],
      }),
    ).toEqual({
      command: "/opt/t3/t3-resource-monitor",
      args: [
        "supervise",
        "--limit-bytes",
        "4294967296",
        "--parent-pid",
        "42",
        "--",
        "/usr/bin/kilo",
        "acp",
        "--stdio",
      ],
    });
  });

  it("leaves the command alone without a supervisor or with the cap disabled", () => {
    const base = { parentPid: 1, command: "kilo", args: ["acp"] } as const;
    expect(
      wrapCommandForHarnessMemoryLimit({ ...base, supervisorPath: undefined, limitBytes: 1 }),
    ).toBeNull();
    expect(wrapCommandForHarnessMemoryLimit({ ...base, supervisorPath: "  ", limitBytes: 1 })).toBe(
      null,
    );
    expect(
      wrapCommandForHarnessMemoryLimit({
        ...base,
        supervisorPath: "/bin/t3-resource-monitor",
        limitBytes: 0,
      }),
    ).toBeNull();
  });
});
