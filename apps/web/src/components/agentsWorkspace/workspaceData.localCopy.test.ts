import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import {
  loadLocalWorkspace,
  markWorkspacePending,
  saveWorkspace,
  seedWorkspace,
} from "./workspaceData";

function fakeStorage(maxValueLength: number) {
  const items = new Map<string, string>();
  return {
    items,
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => {
      if (value.length > maxValueLength) throw new Error("QuotaExceededError");
      items.set(key, value);
    },
    removeItem: (key: string) => {
      items.delete(key);
    },
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("the browser copy of a team workspace", () => {
  it("is dropped when a save no longer fits, so an old copy cannot replace the server's", () => {
    const storage = fakeStorage(Number.POSITIVE_INFINITY);
    vi.stubGlobal("window", { localStorage: storage });
    const old = seedWorkspace("project", "/workspace");
    saveWorkspace(old);
    markWorkspacePending("project", true);
    expect(loadLocalWorkspace("project", "/workspace").pendingLocalEdits).toBe(true);

    const full = fakeStorage(10);
    for (const [key, value] of storage.items) full.items.set(key, value);
    vi.stubGlobal("window", { localStorage: full });
    saveWorkspace({ ...old, updatedAt: "2026-12-08T09:00:00.000Z" });
    markWorkspacePending("project", true);

    const loaded = loadLocalWorkspace("project", "/workspace");
    expect(loaded.localCopy).toBe(false);
    expect(loaded.pendingLocalEdits).toBe(false);
  });
});
