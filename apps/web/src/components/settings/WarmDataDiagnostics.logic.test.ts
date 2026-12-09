import { describe, expect, it } from "vite-plus/test";

import { groupWarmAtoms, warmAtomKind } from "./WarmDataDiagnostics.logic";

describe("warmAtomKind", () => {
  it("keeps the name segments and drops the key", () => {
    expect(warmAtomKind('environment-data:server:tasks:live:{"environmentId":"a"}')).toBe(
      "environment-data:server:tasks:live",
    );
    expect(warmAtomKind("full-file-markdown:/assets/file.md?token=secret")).toBe(
      "full-file-markdown",
    );
    expect(warmAtomKind(null)).toBe("unlabelled");
    expect(warmAtomKind("{}")).toBe("unlabelled");
  });
});

describe("groupWarmAtoms", () => {
  it("counts atoms per kind with their oldest idle time and next expiry", () => {
    const now = 1_000_000;
    const groups = groupWarmAtoms(
      [
        { label: "page:tasks:1", idleTtlMs: 300_000, expiresAt: now + 100_000 },
        { label: "page:tasks:2", idleTtlMs: 300_000, expiresAt: now + 250_000 },
        { label: "file-text:/a", idleTtlMs: 60_000, expiresAt: now + 30_000 },
      ],
      now,
    );
    expect(groups).toEqual([
      { kind: "page:tasks", count: 2, oldestIdleMs: 200_000, nextExpiryMs: 100_000 },
      { kind: "file-text", count: 1, oldestIdleMs: 30_000, nextExpiryMs: 30_000 },
    ]);
  });
});
