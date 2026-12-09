import { describe, expect, it } from "vite-plus/test";

import {
  type PreviewSleepCandidate,
  previewIdleTimeoutMs,
  selectPreviewTabsToSleep,
} from "./previewSleep";

const MINUTE = 60_000;
const NOW = 100 * MINUTE;

const tab = (
  id: string,
  overrides: Partial<PreviewSleepCandidate> = {},
): PreviewSleepCandidate => ({
  id,
  shown: false,
  pinned: false,
  agentActive: false,
  asleep: false,
  lastShownAt: NOW,
  ...overrides,
});

const select = (
  candidates: ReadonlyArray<PreviewSleepCandidate>,
  policy: { idleTimeoutMs?: number | null; maxLiveTabs?: number; sleepAllHidden?: boolean } = {},
) =>
  [
    ...selectPreviewTabsToSleep(candidates, {
      now: NOW,
      idleTimeoutMs: policy.idleTimeoutMs === undefined ? 10 * MINUTE : policy.idleTimeoutMs,
      maxLiveTabs: policy.maxLiveTabs ?? 4,
      ...(policy.sleepAllHidden === undefined ? {} : { sleepAllHidden: policy.sleepAllHidden }),
    }),
  ].toSorted();

describe("selectPreviewTabsToSleep", () => {
  it("sleeps a hidden tab once it has been hidden for the idle timeout", () => {
    expect(
      select([
        tab("fresh", { lastShownAt: NOW - 9 * MINUTE }),
        tab("idle", { lastShownAt: NOW - 10 * MINUTE }),
      ]),
    ).toEqual(["idle"]);
  });

  it("never sleeps for idleness when the timeout is off", () => {
    expect(select([tab("old", { lastShownAt: 0 })], { idleTimeoutMs: null })).toEqual([]);
  });

  it("keeps at most the cap live, sleeping the least recently shown first", () => {
    const candidates = [
      tab("a", { lastShownAt: NOW - 5 }),
      tab("b", { lastShownAt: NOW - 1 }),
      tab("c", { lastShownAt: NOW - 4 }),
      tab("d", { lastShownAt: NOW - 2 }),
      tab("e", { lastShownAt: NOW - 3 }),
    ];
    expect(select(candidates, { maxLiveTabs: 3 })).toEqual(["a", "c"]);
  });

  it("counts shown and pinned tabs against the cap without sleeping them", () => {
    const candidates = [
      tab("shown", { shown: true, lastShownAt: 0 }),
      tab("pinned", { pinned: true, lastShownAt: 0 }),
      tab("recent", { lastShownAt: NOW - 1 }),
      tab("older", { lastShownAt: NOW - 2 }),
    ];
    expect(select(candidates, { maxLiveTabs: 3 })).toEqual(["older"]);
  });

  it("never sleeps a shown or pinned tab, even past the timeout or the cap", () => {
    const candidates = [
      tab("shown", { shown: true, lastShownAt: 0 }),
      tab("audible", { pinned: true, lastShownAt: 0 }),
      tab("loading", { pinned: true, lastShownAt: 0 }),
    ];
    expect(select(candidates, { maxLiveTabs: 1 })).toEqual([]);
    expect(select(candidates, { sleepAllHidden: true })).toEqual([]);
  });

  it("keeps an agent's tab awake unless every hidden tab must sleep", () => {
    const candidates = [tab("agent", { agentActive: true, lastShownAt: 0 })];
    expect(select(candidates, { maxLiveTabs: 0 })).toEqual([]);
    expect(select(candidates, { sleepAllHidden: true })).toEqual(["agent"]);
  });

  it("leaves a sleeping tab asleep when a live slot frees up", () => {
    expect(select([tab("sleeping", { asleep: true })], { maxLiveTabs: 4 })).toEqual(["sleeping"]);
  });

  it("wakes a sleeping tab that is shown again", () => {
    expect(select([tab("back", { asleep: true, shown: true })])).toEqual([]);
  });

  it("sleeps every hidden tab under pressure, ignoring the timeout", () => {
    const candidates = [tab("hidden"), tab("shown", { shown: true })];
    expect(select(candidates, { sleepAllHidden: true })).toEqual(["hidden"]);
  });
});

describe("previewIdleTimeoutMs", () => {
  it("turns minutes into a timeout and zero into none", () => {
    expect(previewIdleTimeoutMs(10)).toBe(10 * MINUTE);
    expect(previewIdleTimeoutMs(0)).toBeNull();
  });
});
