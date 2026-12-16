import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import {
  readUsagePagePreferences,
  resolveUsagePagePreferences,
  saveUsagePagePreferences,
} from "./usagePagePreferences";

const key = "ortres:usage-page-preferences:v1";
let values: Map<string, string>;
let storage: Pick<Storage, "getItem" | "setItem">;

beforeEach(() => {
  values = new Map();
  storage = {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => {
      values.set(key, value);
    },
  };
  vi.stubGlobal("window", { localStorage: storage });
  vi.spyOn(console, "error").mockImplementation(() => {});
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("Usage page preferences", () => {
  it("round-trips hidden providers and reads older saves without them", () => {
    saveUsagePagePreferences({ metric: "cost", windowDays: 7, hiddenProviders: ["codex"] });
    expect(readUsagePagePreferences()?.hiddenProviders).toEqual(["codex"]);

    values.set(key, '{"metric":"tokens","windowDays":30}');
    expect(readUsagePagePreferences()).toEqual({ metric: "tokens", windowDays: 30 });
  });

  // regression: #10189 an invalid saved usage selection was never replaced
  it.each([
    "not-json",
    '{"metric":"unknown","windowDays":7}',
    '{"metric":"cost","windowDays":365}',
  ])("replaces invalid preferences on the next save: %s", (value) => {
    values.set(key, value);
    expect(readUsagePagePreferences()).toBeNull();
    saveUsagePagePreferences({ metric: "tokens", windowDays: 7 });
    expect(readUsagePagePreferences()).toEqual({ metric: "tokens", windowDays: 7 });
  });

  it("opens on Tokens for local inference unless a choice was saved", () => {
    expect(resolveUsagePagePreferences(null, false)).toEqual({ metric: "limits", windowDays: 30 });
    expect(resolveUsagePagePreferences(null, true)).toEqual({ metric: "tokens", windowDays: 30 });
    const saved = { metric: "cost", windowDays: 7 } as const;
    expect(resolveUsagePagePreferences(saved, true)).toBe(saved);
  });

  it("opens on Cost or Tokens when Limits has nothing to show", () => {
    expect(resolveUsagePagePreferences(null, false, false)).toEqual({
      metric: "cost",
      windowDays: 30,
    });
    expect(resolveUsagePagePreferences(null, true, false)).toEqual({
      metric: "tokens",
      windowDays: 30,
    });
  });
});
