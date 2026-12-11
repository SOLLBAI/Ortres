import { describe, expect, it } from "@effect/vitest";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Ref from "effect/Ref";
import * as TestClock from "effect/testing/TestClock";

import {
  compareVersions,
  extensionRoots,
  make,
  newestExtensions,
  parseExtensionManifest,
  userBinCandidates,
} from "./HarnessDiscovery.ts";

const manifest = (value: Record<string, unknown>) => JSON.stringify(value);

describe("parseExtensionManifest", () => {
  it("reads the publisher, name, display name, and version", () => {
    expect(
      parseExtensionManifest(
        manifest({
          publisher: "kilocode",
          name: "kilo-code",
          displayName: "Kilo Code",
          version: "7.8.32",
        }),
      ),
    ).toEqual({ id: "kilocode.kilo-code", name: "Kilo Code", version: "7.8.32" });
  });

  it("keeps the folder name when the manifest has no display name", () => {
    expect(
      parseExtensionManifest(manifest({ publisher: "saoudrizwan", name: "claude-dev" })),
    ).toEqual({ id: "saoudrizwan.claude-dev", name: "claude-dev" });
  });

  it("ignores a manifest without a publisher or name", () => {
    expect(parseExtensionManifest(manifest({ name: "claude-dev" }))).toBeNull();
    expect(parseExtensionManifest("not json")).toBeNull();
    expect(parseExtensionManifest("null")).toBeNull();
  });
});

describe("newestExtensions", () => {
  it("keeps the highest installed version of one extension", () => {
    const older = parseExtensionManifest(
      manifest({ publisher: "saoudrizwan", name: "claude-dev", version: "4.1.27" }),
    );
    const newer = parseExtensionManifest(
      manifest({ publisher: "saoudrizwan", name: "claude-dev", version: "4.1.28" }),
    );
    expect(newestExtensions([older!, newer!, older!])).toEqual([newer]);
  });

  it("treats a versioned manifest as newer than one without a version", () => {
    const unknown = parseExtensionManifest(
      manifest({ publisher: "commandcode", name: "commandcode-vscode" }),
    );
    const versioned = parseExtensionManifest(
      manifest({ publisher: "commandcode", name: "commandcode-vscode", version: "0.2.6" }),
    );
    expect(newestExtensions([unknown!, versioned!])).toEqual([versioned]);
  });
});

describe("compareVersions", () => {
  it("compares dotted versions numerically", () => {
    expect(compareVersions("4.1.28", "4.1.27")).toBeGreaterThan(0);
    expect(compareVersions("7.8.32", "7.10.1")).toBeLessThan(0);
    expect(compareVersions("1.0.0", "1.0.0")).toBe(0);
  });
});

describe("extensionRoots", () => {
  it("looks in the VS Code-family folders under the home directory", () => {
    const roots = extensionRoots("C:\\Users\\dev", "win32", (parts) => parts.join("\\"));
    expect(roots.map((entry) => entry.host)).toEqual([
      "VS Code",
      "VS Code Insiders",
      "VSCodium",
      "Cursor",
      "Windsurf",
      "Trae",
    ]);
    expect(roots[0]?.root).toBe("C:\\Users\\dev\\.vscode\\extensions");
    expect(roots[3]?.root).toBe("C:\\Users\\dev\\.cursor\\extensions");
  });
});

describe("harness discovery scan coordination", () => {
  const emptyResult = {
    harnesses: [],
    scannedAt: "1970-01-01T00:00:00.000Z",
    scannedRoots: ["scan"],
  };

  it.effect("shares one in-flight scan between concurrent fresh calls", () =>
    Effect.gen(function* () {
      const scans = yield* Ref.make(0);
      const gate = yield* Deferred.make<void>();
      const discovery = yield* make(
        Effect.gen(function* () {
          yield* Ref.update(scans, (count) => count + 1);
          yield* Deferred.await(gate);
          return emptyResult;
        }),
      );

      const first = yield* Effect.forkChild(discovery.discover({ fresh: true }));
      const second = yield* Effect.forkChild(discovery.discover({ fresh: true }));
      yield* Effect.yieldNow;
      yield* Deferred.succeed(gate, undefined);
      const results = yield* Effect.all([Fiber.join(first), Fiber.join(second)]);

      expect(yield* Ref.get(scans)).toBe(1);
      expect(results[0]).toBe(results[1]);
    }).pipe(Effect.provide(NodeServices.layer)),
  );

  it.effect("rate-limits fresh scans while keeping the ordinary cache", () =>
    Effect.gen(function* () {
      const scans = yield* Ref.make(0);
      const discovery = yield* make(
        Effect.gen(function* () {
          const scan = yield* Ref.get(scans);
          yield* Ref.set(scans, scan + 1);
          return { ...emptyResult, scannedRoots: [`scan-${scan}`] };
        }),
      );

      const first = yield* discovery.discover({ fresh: true });
      expect(yield* discovery.discover({ fresh: true })).toBe(first);
      expect(yield* Ref.get(scans)).toBe(1);

      yield* TestClock.adjust("4 seconds");
      expect(yield* discovery.discover({ fresh: true })).toBe(first);
      expect(yield* Ref.get(scans)).toBe(1);

      yield* TestClock.adjust("1 second");
      const rescanned = yield* discovery.discover({ fresh: true });
      expect(rescanned).not.toBe(first);
      expect(yield* Ref.get(scans)).toBe(2);

      expect(yield* discovery.discover({})).toBe(rescanned);
      expect(yield* Ref.get(scans)).toBe(2);

      yield* TestClock.adjust("30 seconds");
      yield* discovery.discover({});
      expect(yield* Ref.get(scans)).toBe(3);
    }).pipe(Effect.provide(NodeServices.layer)),
  );
});

describe("userBinCandidates", () => {
  const join = (parts: ReadonlyArray<string>) => parts.join("\\");
  it("looks in npm, bun, scoop and the tool's own bin folder on Windows", () => {
    const candidates = userBinCandidates({
      home: "C:\\Users\\me",
      platform: "win32",
      environment: { APPDATA: "C:\\Users\\me\\AppData\\Roaming" },
      join,
      harnessId: "opencode",
      commands: ["opencode"],
    });
    expect(candidates).toContain("C:\\Users\\me\\AppData\\Roaming\\npm\\opencode.cmd");
    expect(candidates).toContain("C:\\Users\\me\\.bun\\bin\\opencode.exe");
    expect(candidates).toContain("C:\\Users\\me\\scoop\\shims\\opencode.exe");
    expect(candidates).toContain("C:\\Users\\me\\.opencode\\bin\\opencode.exe");
  });

  it("uses the tool's short name for its home folder", () => {
    const candidates = userBinCandidates({
      home: "/home/me",
      platform: "linux",
      environment: {},
      join: (parts) => parts.join("/"),
      harnessId: "kilo-code",
      commands: ["kilo"],
    });
    expect(candidates).toContain("/home/me/.kilo/bin/kilo");
    expect(candidates).toContain("/home/me/.bun/bin/kilo");
  });
});
