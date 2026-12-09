import { create } from "zustand";

import {
  type PreviewSleepCandidate,
  type PreviewSleepPolicy,
  selectPreviewTabsToSleep,
} from "./previewSleep";

export type PreviewSleepFacts = Omit<PreviewSleepCandidate, "asleep" | "lastShownAt">;

interface PreviewSleepState {
  /** Runtime tab ids whose `<webview>` is unmounted until they are shown or woken. */
  readonly sleeping: Readonly<Record<string, true>>;
  readonly lastShownAt: Readonly<Record<string, number>>;
  /** Views showing each tab; a tab with a view is never asleep. */
  readonly viewers: Readonly<Record<string, number>>;
  readonly shownIds: ReadonlySet<string>;
}

const EMPTY_SHOWN_IDS: ReadonlySet<string> = new Set();

export const usePreviewSleepStore = create<PreviewSleepState>()(() => ({
  sleeping: {},
  lastShownAt: {},
  viewers: {},
  shownIds: EMPTY_SHOWN_IDS,
}));

const withoutKey = <T>(record: Readonly<Record<string, T>>, key: string) => {
  if (!(key in record)) return record;
  const { [key]: _removed, ...rest } = record;
  return rest;
};

/** Wakes a sleeping tab, counting it as just used so the next pass keeps it live. */
export function wakePreviewTab(tabId: string, now = Date.now()): void {
  usePreviewSleepStore.setState((state) => ({
    sleeping: withoutKey(state.sleeping, tabId),
    lastShownAt: { ...state.lastShownAt, [tabId]: now },
  }));
}

/** Marks a tab as shown by a view for as long as the returned release is not called. */
export function acquirePreviewTabViewer(tabId: string): () => void {
  let released = false;
  usePreviewSleepStore.setState((state) => ({
    viewers: { ...state.viewers, [tabId]: (state.viewers[tabId] ?? 0) + 1 },
  }));
  wakePreviewTab(tabId);
  return () => {
    if (released) return;
    released = true;
    usePreviewSleepStore.setState((state) => {
      const count = state.viewers[tabId] ?? 0;
      return {
        viewers:
          count <= 1 ? withoutKey(state.viewers, tabId) : { ...state.viewers, [tabId]: count - 1 },
        lastShownAt: { ...state.lastShownAt, [tabId]: Date.now() },
      };
    });
  };
}

export function isPreviewTabViewed(state: PreviewSleepState, tabId: string): boolean {
  return (state.viewers[tabId] ?? 0) > 0;
}

/**
 * Runs one sleep pass over the tabs this window hosts. A tab shown now or at the last pass
 * counts as shown until now, so its idle time starts when it was hidden.
 */
export function runPreviewSleepPass(
  tabs: ReadonlyArray<PreviewSleepFacts>,
  policy: PreviewSleepPolicy,
): void {
  usePreviewSleepStore.setState((state) => {
    const lastShownAt: Record<string, number> = {};
    const shownIds = new Set<string>();
    const candidates = tabs.map((tab): PreviewSleepCandidate => {
      const shown = tab.shown || isPreviewTabViewed(state, tab.id);
      if (shown) shownIds.add(tab.id);
      const seen =
        shown || state.shownIds.has(tab.id)
          ? policy.now
          : (state.lastShownAt[tab.id] ?? policy.now);
      lastShownAt[tab.id] = seen;
      return {
        ...tab,
        shown,
        asleep: state.sleeping[tab.id] === true,
        lastShownAt: seen,
      };
    });
    const selected = selectPreviewTabsToSleep(candidates, policy);
    const sleeping: Record<string, true> = {};
    for (const id of selected) sleeping[id] = true;
    return {
      sleeping: sameKeys(state.sleeping, sleeping) ? state.sleeping : sleeping,
      lastShownAt,
      shownIds,
    };
  });
}

const sameKeys = (left: Readonly<Record<string, true>>, right: Readonly<Record<string, true>>) => {
  const leftKeys = Object.keys(left);
  return leftKeys.length === Object.keys(right).length && leftKeys.every((key) => key in right);
};

export function usePreviewTabAsleep(tabId: string | null): boolean {
  return usePreviewSleepStore((state) => tabId !== null && state.sleeping[tabId] === true);
}
