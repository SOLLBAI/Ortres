import { describe, expect, it } from "@effect/vitest";

import {
  compareVersions,
  extensionRoots,
  newestExtensions,
  parseExtensionManifest,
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
