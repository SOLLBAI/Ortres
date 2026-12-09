import { beforeEach, describe, expect, it } from "vite-plus/test";

import {
  acquirePreviewTabViewer,
  type PreviewSleepFacts,
  runPreviewSleepPass,
  usePreviewSleepStore,
  wakePreviewTab,
} from "./previewSleepStore";

const MINUTE = 60_000;
const facts = (id: string, overrides: Partial<PreviewSleepFacts> = {}): PreviewSleepFacts => ({
  id,
  shown: false,
  pinned: false,
  agentActive: false,
  ...overrides,
});
const pass = (tabs: ReadonlyArray<PreviewSleepFacts>, now: number, maxLiveTabs = 4) =>
  runPreviewSleepPass(tabs, { now, idleTimeoutMs: 10 * MINUTE, maxLiveTabs });
const sleepingIds = () => Object.keys(usePreviewSleepStore.getState().sleeping).toSorted();

describe("runPreviewSleepPass", () => {
  beforeEach(() => {
    usePreviewSleepStore.setState({
      sleeping: {},
      lastShownAt: {},
      viewers: {},
      shownIds: new Set(),
    });
  });

  it("starts the idle timeout when a tab is hidden, not when it was first shown", () => {
    pass([facts("a", { shown: true })], 0);
    pass([facts("a", { shown: true })], 30 * MINUTE);
    pass([facts("a")], 31 * MINUTE);
    pass([facts("a")], 40 * MINUTE);
    expect(sleepingIds()).toEqual([]);
    pass([facts("a")], 41 * MINUTE);
    expect(sleepingIds()).toEqual(["a"]);
  });

  it("keeps a sleeping tab asleep until a view shows it", () => {
    pass([facts("a")], 0);
    pass([facts("a")], 10 * MINUTE);
    expect(sleepingIds()).toEqual(["a"]);
    const release = acquirePreviewTabViewer("a");
    expect(sleepingIds()).toEqual([]);
    pass([facts("a")], 11 * MINUTE);
    expect(sleepingIds()).toEqual([]);
    release();
  });

  it("counts a woken tab as just used, so the cap keeps it over older ones", () => {
    pass([facts("a"), facts("b")], 0, 1);
    pass([facts("a"), facts("b")], 1, 1);
    const asleep = sleepingIds();
    expect(asleep).toHaveLength(1);
    wakePreviewTab(asleep[0]!, 2);
    pass([facts("a"), facts("b")], 3, 1);
    expect(sleepingIds()).toEqual(asleep[0] === "a" ? ["b"] : ["a"]);
  });
});
