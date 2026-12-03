import { afterEach, describe, expect, it, vi } from "vite-plus/test";

type StoredRows = Map<string, unknown>;

function createIndexedDb(rows: StoredRows, options: { failOpen?: boolean } = {}) {
  const database = {
    objectStoreNames: { contains: () => true },
    transaction: () => {
      const transaction = {
        objectStore: () => ({
          get: (key: string) => {
            const request = {} as {
              result?: unknown;
              onsuccess?: () => void;
              onerror?: () => void;
            };
            queueMicrotask(() => {
              request.result = rows.get(key);
              request.onsuccess?.();
            });
            return request;
          },
          put: (value: unknown, key: string) => {
            rows.set(key, value);
          },
          delete: (key: string) => {
            rows.delete(key);
          },
        }),
        oncomplete: undefined as (() => void) | undefined,
        onerror: undefined as (() => void) | undefined,
        onabort: undefined as (() => void) | undefined,
      };
      queueMicrotask(() => transaction.oncomplete?.());
      return transaction;
    },
    close: vi.fn(),
  };

  return {
    open: vi.fn(() => {
      const request = {} as {
        result?: typeof database;
        onupgradeneeded?: () => void;
        onsuccess?: () => void;
        onerror?: () => void;
        onblocked?: () => void;
      };
      queueMicrotask(() => {
        if (options.failOpen === true) {
          request.onerror?.();
          return;
        }
        request.result = database;
        request.onsuccess?.();
      });
      return request;
    }),
  };
}

const setting = (html: string, name: string) => ({
  kind: "html" as const,
  html,
  name,
  enabled: true,
  opacity: 0.6,
  updatedAt: "2026-12-02T00:00:00.000Z",
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe("htmlBackgroundStore", () => {
  it("hydrates the saved background before the first render needs it", async () => {
    vi.stubGlobal(
      "indexedDB",
      createIndexedDb(
        new Map([["backgrounds", { custom: setting("<h1>saved</h1>", "saved.html") }]]),
      ),
    );
    const store = await import("./htmlBackgroundStore");

    await expect(store.loadHtmlBackgrounds("custom")).resolves.toEqual({ status: "ready" });
    expect(store.getHtmlBackground("custom")?.name).toBe("saved.html");
  });

  it("reports a failed read instead of hydrating an empty store forever", async () => {
    vi.stubGlobal("indexedDB", createIndexedDb(new Map(), { failOpen: true }));
    const store = await import("./htmlBackgroundStore");

    await expect(store.loadHtmlBackgrounds("custom")).resolves.toEqual({ status: "error" });
    expect(store.getHtmlBackground("custom")).toBeNull();

    vi.stubGlobal(
      "indexedDB",
      createIndexedDb(
        new Map([["backgrounds", { custom: setting("<h1>later</h1>", "later.html") }]]),
      ),
    );
    await expect(store.loadHtmlBackgrounds("custom")).resolves.toEqual({ status: "ready" });
    expect(store.getHtmlBackground("custom")?.name).toBe("later.html");
  });

  it("keeps the content revision stable across opacity edits", async () => {
    vi.stubGlobal("indexedDB", createIndexedDb(new Map()));
    const store = await import("./htmlBackgroundStore");
    await store.loadHtmlBackgrounds("custom");

    store.saveHtmlBackground("custom", { html: "<h1>new</h1>", name: "new.html" });
    const revision = store.getHtmlBackground("custom")?.revision;
    expect(revision).toBeTruthy();

    store.setHtmlBackgroundOpacity("custom", 0.4);
    expect(store.getHtmlBackground("custom")?.revision).toBe(revision);
    expect(store.getHtmlBackground("custom")?.opacity).toBe(0.4);
  });

  it("keeps an import made while hydration is in flight", async () => {
    const rows = new Map<string, unknown>([
      ["backgrounds", { custom: setting("<h1>old</h1>", "old.html") }],
    ]);
    vi.stubGlobal("indexedDB", createIndexedDb(rows));
    const store = await import("./htmlBackgroundStore");

    store.saveHtmlBackground("custom", { html: "<h1>new</h1>", name: "new.html" });
    await store.loadHtmlBackgrounds("custom");

    expect(store.getHtmlBackground("custom")?.name).toBe("new.html");
    await vi.waitFor(() => {
      const written = rows.get("backgrounds") as Record<string, { name: string }> | undefined;
      expect(written?.custom?.name).toBe("new.html");
    });
  });
});
