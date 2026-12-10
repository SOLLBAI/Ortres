import { describe, expect, it } from "vite-plus/test";

import { migrateLegacyStorageKeys } from "./legacyStorageKeys";

function memoryStorage(entries: Record<string, string>): Storage {
  const items = new Map(Object.entries(entries));
  return {
    get length() {
      return items.size;
    },
    key: (index) => [...items.keys()][index] ?? null,
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
    clear: () => items.clear(),
  };
}

describe("migrateLegacyStorageKeys", () => {
  it("moves t3code: keys to ortres: and keeps a value already saved under the new key", () => {
    const storage = memoryStorage({
      "t3code:theme": "dark",
      "t3code:last-editor": "vscode",
      "ortres:last-editor": "zed",
      unrelated: "x",
    });
    expect(migrateLegacyStorageKeys(storage)).toBe(2);
    expect(storage.getItem("ortres:theme")).toBe("dark");
    expect(storage.getItem("ortres:last-editor")).toBe("zed");
    expect(storage.getItem("t3code:theme")).toBeNull();
    expect(storage.getItem("unrelated")).toBe("x");
  });
});
